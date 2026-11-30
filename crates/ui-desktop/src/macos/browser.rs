//! Routes Phoenix's `AppKit` web links to the chosen macOS browser.

use std::{
   ffi::CStr,
   process::{
      Command,
      Stdio,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
   thread,
};

use super::{
   Id,
   Sel,
   class,
   ns_string,
   platform,
   sel,
   send,
   send_cstr,
   send_id,
   send_index,
   send_usize,
};
use crate::Error;

type OpenUrl = unsafe extern "C" fn(Id, Sel, Id) -> bool;

unsafe extern "C" {
   fn class_getInstanceMethod(class: Id, selector: Sel) -> Id;
   fn method_getImplementation(method: Id) -> Option<OpenUrl>;
   fn method_setImplementation(method: Id, implementation: OpenUrl) -> Option<OpenUrl>;
}

static ORIGINAL: OnceLock<Option<OpenUrl>> = OnceLock::new();
static PREFERRED: Mutex<Option<String>> = Mutex::new(None);

pub struct Browser {
   pub id:   String,
   pub name: String,
}

pub fn install() {
   ORIGINAL.get_or_init(|| {
      // SAFETY: NSWorkspace's openURL: has the OpenUrl ABI on macOS arm64.
      unsafe {
         let method = class_getInstanceMethod(class(c"NSWorkspace"), sel(c"openURL:"));
         if method.is_null() || method_getImplementation(method).is_none() {
            return None;
         }
         method_setImplementation(method, open_url)
      }
   });
}

pub fn available() -> bool {
   ORIGINAL.get().is_some_and(Option::is_some)
}

pub fn preferred() -> Option<String> {
   PREFERRED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clone()
}

pub fn set_preferred(id: Option<String>) {
   *PREFERRED.lock().unwrap_or_else(PoisonError::into_inner) = id;
}

/// Reads Launch Services' HTTPS handlers. Call on the `AppKit` main thread.
#[must_use]
pub fn installed() -> Vec<Browser> {
   // SAFETY: the settings click runs on the main thread in its autorelease pool.
   unsafe {
      let workspace = send(class(c"NSWorkspace"), sel(c"sharedWorkspace"));
      let probe = send_id(
         class(c"NSURL"),
         sel(c"URLWithString:"),
         ns_string("https://example.com"),
      );
      let urls = send_id(workspace, sel(c"URLsForApplicationsToOpenURL:"), probe);
      let mut browsers = Vec::<Browser>::new();
      for index in 0..send_usize(urls, sel(c"count")) {
         let url = send_index(urls, sel(c"objectAtIndex:"), index);
         let bundle = send_id(class(c"NSBundle"), sel(c"bundleWithURL:"), url);
         let Some(id) = string(send(bundle, sel(c"bundleIdentifier"))) else {
            continue;
         };
         if browsers.iter().any(|browser| browser.id == id) {
            continue;
         }
         let path = send(url, sel(c"path"));
         let manager = send(class(c"NSFileManager"), sel(c"defaultManager"));
         let name = string(send_id(manager, sel(c"displayNameAtPath:"), path))
            .unwrap_or_else(|| id.clone());
         browsers.push(Browser { id, name });
      }
      browsers.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
      browsers
   }
}

/// The string must be an `NSString` or nil, alive for the duration of this
/// call.
unsafe fn string(value: Id) -> Option<String> {
   // SAFETY: NSString owns the NUL-terminated UTF-8 bytes until this call returns.
   unsafe {
      let ptr = send_cstr(value, sel(c"UTF8String"));
      if ptr.is_null() {
         return None;
      }
      CStr::from_ptr(ptr).to_str().ok().map(str::to_owned)
   }
}

unsafe extern "C" fn open_url(workspace: Id, selector: Sel, url: Id) -> bool {
   if let Some(browser) = preferred() {
      // SAFETY: AppKit passes an NSURL to openURL:. We copy its string before
      // handing the open off to the worker.
      let target = unsafe { string(send(url, sel(c"absoluteString"))) };
      if let Some(target) = target.filter(|value| web_url(value))
         && open_in_browser(browser, target).is_ok()
      {
         return true;
      }
   }
   // SAFETY: the IMP is AppKit's previous implementation of this method.
   // Waiting also covers calls arriving while install is publishing the IMP.
   unsafe {
      ORIGINAL
         .wait()
         .is_some_and(|open| open(workspace, selector, url))
   }
}

fn web_url(url: &str) -> bool {
   url.split_once(':').is_some_and(|(scheme, _)| {
      scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
   })
}

fn open_in_browser(browser: String, url: String) -> Result<(), Error> {
   thread::Builder::new()
      .name("sunbird-browser".to_owned())
      .spawn(move || {
         let mut open = Command::new("/usr/bin/open");
         open
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
         if !open
            .args(["-b", &browser, "--", &url])
            .status()
            .is_ok_and(|s| s.success())
         {
            let mut fallback = Command::new("/usr/bin/open");
            let _ = fallback
               .args(["--", &url])
               .stdin(Stdio::null())
               .stdout(Stdio::null())
               .stderr(Stdio::null())
               .status();
         }
      })
      .map(|_| ())
      .map_err(|err| platform(format!("could not start browser opener: {err}")))
}

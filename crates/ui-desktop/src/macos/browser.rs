//! Routes Phoenix's `AppKit` web links to the chosen macOS browser.

use std::{
   ffi::{
      CStr,
      c_void,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use block2::RcBlock;

use super::{
   Id,
   Sel,
   class,
   ns_string,
   objc_msgSend,
   on_main,
   sel,
   send,
   send_cstr,
   send_id,
   send_index,
   send_usize,
};

msg_send!(send_open(urls: Id, application: Id, config: Id, completion: *const c_void) -> ());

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
      if let Some(target) = target.filter(|value| web_url(value)) {
         on_main(move || open_in_browser(&browser, target));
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

/// Runs on the main queue, inside `AppKit`'s autorelease pool.
fn open_in_browser(browser: &str, target: String) {
   // SAFETY: The Objective-C objects are local to the main queue. AppKit
   // copies its completion block before returning.
   unsafe {
      let workspace = send(class(c"NSWorkspace"), sel(c"sharedWorkspace"));
      let url = ns_url(&target);
      if url.is_null() {
         return;
      }
      let app = send_id(
         workspace,
         sel(c"URLForApplicationWithBundleIdentifier:"),
         ns_string(browser),
      );
      if app.is_null() {
         open_default(workspace, url);
         return;
      }

      let urls = send_id(class(c"NSArray"), sel(c"arrayWithObject:"), url);
      let config = send(
         class(c"NSWorkspaceOpenConfiguration"),
         sel(c"configuration"),
      );
      let completion = RcBlock::new(move |_: Id, error: Id| {
         if !error.is_null() {
            let target = target.clone();
            on_main(move || {
               fallback(&target);
            });
         }
      });
      send_open(
         workspace,
         sel(c"openURLs:withApplicationAtURL:configuration:completionHandler:"),
         urls,
         app,
         config,
         RcBlock::as_ptr(&completion).cast(),
      );
   }
}

fn fallback(target: &str) {
   // SAFETY: The fallback runs on the main queue and creates its own NSURL.
   unsafe {
      let workspace = send(class(c"NSWorkspace"), sel(c"sharedWorkspace"));
      open_default(workspace, ns_url(target));
   }
}

/// Call on the main queue within an autorelease pool.
unsafe fn ns_url(target: &str) -> Id {
   // SAFETY: The string lives for the NSURL constructor call.
   unsafe { send_id(class(c"NSURL"), sel(c"URLWithString:"), ns_string(target)) }
}

/// The workspace and URL must be live `AppKit` objects.
unsafe fn open_default(workspace: Id, url: Id) {
   if let Some(original) = ORIGINAL.wait() {
      // SAFETY: Use the saved IMP directly so fallback does not re-enter the hook.
      unsafe { original(workspace, sel(c"openURL:"), url) };
   }
}

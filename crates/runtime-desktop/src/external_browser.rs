//! The browser preference affects Phoenix's macOS web links only.

use std::{
   fs,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
   time::Duration,
};

use phoenix_ui_desktop::{
   browser,
   toast,
};

use crate::modal::{
   self,
   ChoiceOption,
   ModalSection,
};

static PATH: OnceLock<PathBuf> = OnceLock::new();
static SAVE: Mutex<()> = Mutex::new(());

pub fn init(home: &Path) {
   let path = PATH.get_or_init(|| home.join("external-browser"));
   match fs::read_to_string(path) {
      Ok(text) if !text.trim().is_empty() => {
         browser::set_preferred(Some(text.trim().to_owned()));
      },
      Ok(_) => {},
      Err(err) if err.kind() == std::io::ErrorKind::NotFound => {},
      Err(err) => log::warn!("external browser preference: {err}"),
   }
   browser::install();
}

pub fn choose() {
   let current = browser::preferred();
   let choices = std::iter::once((None, "System Default".to_owned()))
      .chain(
         browser::installed()
            .into_iter()
            .map(|app| (Some(app.id), app.name)),
      )
      .collect::<Vec<_>>();
   let label = choices.iter().find(|(id, _)| id == &current).map_or(
      "System Default (selected browser unavailable)",
      |(_, name)| name.as_str(),
   );
   let options = choices
      .iter()
      .map(|(_, label)| {
         ChoiceOption {
            label:  label.clone(),
            danger: false,
         }
      })
      .collect();
   let dialog = modal::open_choice(
      "Open external links in".to_owned(),
      Some(ModalSection::Text {
         title: None,
         text:  format!("Current browser: {label}"),
      }),
      options,
   );
   std::thread::spawn(move || {
      let Some(index) = dialog.wait(Duration::from_secs(300)) else {
         modal::dismiss_choice(&dialog);
         return;
      };
      if let Ok(index) = usize::try_from(index)
         && let Some((id, _)) = choices.into_iter().nth(index)
         && let Err(err) = save(id)
      {
         log::warn!("external browser preference: {err}");
         toast("Could not save your external browser preference.");
      }
   });
}

fn save(id: Option<String>) -> std::io::Result<()> {
   let _saving = SAVE.lock().unwrap_or_else(PoisonError::into_inner);
   let path = PATH
      .get()
      .ok_or_else(|| std::io::Error::other("browser settings unavailable"))?;
   let tmp = path.with_extension("tmp");
   fs::write(&tmp, id.as_deref().unwrap_or_default()).and_then(|()| fs::rename(&tmp, path))?;
   browser::set_preferred(id);
   Ok(())
}

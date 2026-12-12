//! Always shows every message button, whether or not Shift is held, after
//! Vencord's ShowAllMessageButtons.
//!
//! Desktop Phoenix's message hover bar keeps Copy Message ID, Copy Link, Mark
//! Unread, Bookmark, Pin, Create Thread and Reply for when Shift is held, and
//! then also shows Delete in More's place where the message can be deleted. No
//! plugin API reaches that bar, so this loads a native library (`native/`) that
//! hooks the function building the bar's buttons and tells it Shift is held, as
//! Vencord's plugin does on the web.

use sunbird::plugin::{
   log::{
      Level,
      write,
   },
   native,
   ui,
};

/// The library, pinned by hash. Set when building, so a release and the library
/// it was built with always match.
const LIBRARY: Option<(&str, &str)> = pinned(
   option_env!("SHOW_ALL_MESSAGE_BUTTONS_NATIVE_MACOS_ARM64_URL"),
   option_env!("SHOW_ALL_MESSAGE_BUTTONS_NATIVE_MACOS_ARM64_SHA256"),
);

const fn pinned(
   url: Option<&'static str>,
   sha256: Option<&'static str>,
) -> Option<(&'static str, &'static str)> {
   match (url, sha256) {
      (Some(url), Some(sha256)) => Some((url, sha256)),
      _ => None,
   }
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {}

struct ShowAllMessageButtons;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [native],
   description: "Always show all message buttons no matter if you are holding the shift key or not",
   version: "0.1.0",
   author: "Nuckyz (Vencord)",
   platform: ["macos-arm64"],
   min_sunbird: "2026.12.06.2239",
   warning: "Downloads and runs native code inside Discord to show the message buttons Shift shows",
)]
impl Plugin for ShowAllMessageButtons {
   async fn init() -> Result<(), String> {
      let (url, sha256) = LIBRARY.ok_or("no native library for this platform in this build")?;
      let library = native::load(url.to_owned(), sha256.to_owned())
         .await
         .inspect_err(|_| {
            ui::toast("ShowAllMessageButtons couldn't patch this Discord build");
         })?;
      if let Ok(Some(status)) = native::call(library, "status", &[]) {
         write(Level::Info, &String::from_utf8_lossy(&status));
      }
      Ok(())
   }
}

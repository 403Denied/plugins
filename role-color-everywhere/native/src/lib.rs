//! Shows role colors where Desktop Phoenix draws none, as a Sunbird native
//! library the `role-color-everywhere` plugin loads.
//!
//! Desktop Phoenix draws member list role headers, voice users, mentions, the
//! reactors list and poll results in its own Rust code, which no plugin API
//! reaches. This finds each one and hooks the instruction that picks its color
//! ([`stub`]), swapping in a role color from the tables the plugin sends.

#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

mod a64;
mod code;
mod colors;
mod gradient;
mod member_list;
mod mentions;
mod stub;
#[cfg(test)] mod tests;
mod text_builder;
mod voice;

use std::{
   ffi::c_void,
   panic::AssertUnwindSafe,
   sync::{
      Mutex,
      PoisonError,
      RwLock,
   },
};

/// The [`Api`] version this library reads.
const ABI_VERSION: u32 = 1;

/// What `sunbird_native_init` receives, laid out as Sunbird's
/// `phoenix_runtime::native::Api`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Api {
   pub version:       u32,
   pub context:       usize,
   pub log:           unsafe extern "C" fn(context: usize, level: u32, text: *const u8, len: usize),
   pub hook: unsafe extern "C" fn(
      context: usize,
      target: *mut c_void,
      detour: *mut c_void,
      original: *mut *mut c_void,
   ) -> i32,
   pub unhook:        unsafe extern "C" fn(context: usize, target: *mut c_void) -> i32,
   pub query: unsafe extern "C" fn(
      context: usize,
      what: *const u8,
      len: usize,
      reply: Reply,
      slot: *mut c_void,
   ) -> i32,
   pub observe_draw:  unsafe extern "C" fn(context: usize, callback: Option<DrawCallback>) -> i32,
   pub redraw:        unsafe extern "C" fn(context: usize),
   pub index:         unsafe extern "C" fn(context: usize) -> *const c_void,
   pub cached: unsafe extern "C" fn(
      context: usize,
      name: *const u8,
      len: usize,
      reply: Reply,
      slot: *mut c_void,
   ) -> i32,
   pub cache: unsafe extern "C" fn(
      context: usize,
      name: *const u8,
      len: usize,
      value: *const u8,
      value_len: usize,
   ) -> i32,
   pub keep_frames:   unsafe extern "C" fn(context: usize, on: i32) -> i32,
   pub present_again: unsafe extern "C" fn(context: usize, pace_with_display: i32),
}

/// How Sunbird and this library answer: `reply(slot, bytes, len)` copies the
/// bytes.
pub type Reply = unsafe extern "C" fn(slot: *mut c_void, bytes: *const u8, len: usize);

/// What [`Api::observe_draw`] runs: GPUI's renderer, then 1 before a draw and
/// 0 after it.
pub type DrawCallback = unsafe extern "C" fn(renderer: usize, entering: i32);

/// Sunbird's API, kept from the last `sunbird_native_init`. Its functions
/// live in Sunbird, which outlives this library's use.
static API: RwLock<Option<Api>> = RwLock::new(None);

fn api() -> Option<Api> {
   *API.read().unwrap_or_else(PoisonError::into_inner)
}

/// What the last `sunbird_native_init` did, which `status` answers.
static STATUS: Mutex<String> = Mutex::new(String::new());

fn set_status(text: String) {
   *STATUS.lock().unwrap_or_else(PoisonError::into_inner) = text;
}

#[derive(Clone, Copy)]
enum Level {
   Error = 0,
   Warn  = 1,
   Info  = 2,
}

fn log(level: Level, text: &str) {
   let Some(api) = api() else {
      #[cfg(test)]
      eprintln!("{text}");
      return;
   };
   // SAFETY: `log` reads `len` bytes of `text`, which outlives the call.
   unsafe { (api.log)(api.context, level as u32, text.as_ptr(), text.len()) };
}

/// Runs `f`, or gives `fallback` when it panics: a panic unwinding into
/// Discord's frames would end Discord.
fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
   std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// The index of Discord's code Sunbird built, as `phoenix_sigs::index::Parts`.
/// Blocks for seconds the first time any library asks.
fn index_parts() -> Option<&'static phoenix_sigs::index::Parts> {
   let api = api()?;
   // SAFETY: Sunbird's `index` takes the context it gave.
   let parts = unsafe { (api.index)(api.context) };
   // SAFETY: Sunbird keeps the parts it returns for the life of the process.
   unsafe { parts.cast::<phoenix_sigs::index::Parts>().as_ref() }
}

/// `locate`'s result, saved by Sunbird under `name` for this Discord build and
/// this library: the saved one when there is one, else `locate`'s, saved for
/// the next start, a miss too, so a build it doesn't match isn't searched
/// again.
fn cached<T: serde::Serialize + serde::de::DeserializeOwned>(
   name: &str,
   locate: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
   let Some(api) = api() else {
      return locate();
   };
   let mut saved = None::<Vec<u8>>;
   // SAFETY: `name` and `saved` outlive the call, and `take_reply` writes the
   // type `saved` has.
   let known = unsafe {
      (api.cached)(
         api.context,
         name.as_ptr(),
         name.len(),
         take_reply,
         (&raw mut saved).cast(),
      )
   };
   if known == 0
      && let Some(found) = saved.and_then(|bytes| serde_json::from_slice(&bytes).ok())
   {
      return found;
   }
   let found = locate();
   if let Ok(json) = serde_json::to_vec(&found) {
      // SAFETY: `name` and `json` outlive the call.
      let status = unsafe {
         (api.cache)(
            api.context,
            name.as_ptr(),
            name.len(),
            json.as_ptr(),
            json.len(),
         )
      };
      if status != 0 {
         log(Level::Warn, &format!("Sunbird didn't save {name}"));
      }
   }
   found
}

/// Takes a reply from Sunbird into the `Option<Vec<u8>>` at `slot`.
unsafe extern "C" fn take_reply(slot: *mut c_void, bytes: *const u8, len: usize) {
   if slot.is_null() || bytes.is_null() {
      return;
   }
   // SAFETY: `slot` is the `Option<Vec<u8>>` the caller passed, and Sunbird
   // passes `len` readable bytes.
   unsafe {
      *slot.cast::<Option<Vec<u8>>>() = Some(std::slice::from_raw_parts(bytes, len).to_vec());
   }
}

/// Hooks `target` through Sunbird with site `site`'s stub, which runs
/// `handler` there.
fn hook(site: usize, target: usize, handler: stub::Handler) -> Result<(), String> {
   let api = api().ok_or("Sunbird's API is gone")?;
   let (Some(slot), Some(detour)) = (stub::SITE.get(site), stub::stub(site)) else {
      return Err(format!("no hook site {site}"));
   };
   slot.set_handler(handler);
   // SAFETY: the stub keeps every register but those its handler changes, and
   // reads the original from the site's static slot, laid out as the
   // `*mut c_void` Sunbird writes.
   let status = unsafe {
      (api.hook)(
         api.context,
         std::ptr::with_exposed_provenance_mut(target),
         detour,
         slot.original.as_ptr(),
      )
   };
   if status == 0 {
      Ok(())
   } else {
      Err(format!("Sunbird refused to hook {target:#x} (see its log)"))
   }
}

/// Asks every visible window for a frame.
fn redraw() {
   if let Some(api) = api() {
      // SAFETY: no preconditions beyond a live API.
      unsafe { (api.redraw)(api.context) };
   }
}

/// Logs what failed and keeps what was hooked.
fn place(done: &mut Vec<String>, what: &str, result: Result<String, String>) {
   match result {
      Ok(hooked) => done.push(hooked),
      Err(err) => log(Level::Warn, &format!("{what}: {err}")),
   }
}

/// Hooks each place this library colors that it finds. A place whose shape
/// isn't there exactly once is left alone.
fn start() -> Result<String, String> {
   code::running(|code| {
      let at = |addr: usize| format!("{:#x}", code.offset(addr));
      let mut done = Vec::new();
      let found = code
         .found("member_list", member_list::locate)
         .and_then(|found| {
            member_list::install(&found);
            hook(1, found.site, member_list::on_color)?;
            Ok(format!("member list role headers ({})", at(found.site)))
         });
      place(&mut done, "member list role headers", found);
      let found = code
         .found("member_list_plain", member_list::locate_plain)
         .and_then(|found| {
            member_list::install_plain(&found);
            hook(6, found.id_site, member_list::on_plain_id)?;
            hook(7, found.color_site, member_list::on_plain_color)?;
            Ok(format!(
               "member list plain role headers ({})",
               at(found.color_site)
            ))
         });
      place(&mut done, "member list plain role headers", found);
      let found = code.found("voice", voice::locate).and_then(|found| {
         voice::install(&found);
         hook(5, found.paint, voice::on_paint)?;
         hook(2, found.site, voice::on_color)?;
         Ok(format!(
            "voice user names ({}, {})",
            at(found.site),
            at(found.paint)
         ))
      });
      place(&mut done, "voice user names", found);
      let found = code.found("mentions", mentions::locate).and_then(|found| {
         hook(0, found.pill, mentions::on_pill)?;
         mentions::install(&found);
         hook(4, found.handler, mentions::on_handler)?;
         Ok(format!(
            "user mentions ({}, {})",
            at(found.handler),
            at(found.pill)
         ))
      });
      place(&mut done, "mentions", found);
      let found = code
         .found("text_builder", text_builder::locate)
         .and_then(|found| {
            let mut callers = Vec::new();
            let mut names = Vec::new();
            for (what, caller) in [
               ("reactors list", &found.reactors),
               ("poll results", &found.voters),
            ] {
               match caller {
                  Ok(caller) => {
                     callers.push(*caller);
                     names.push(what);
                  },
                  Err(err) => log(Level::Warn, &format!("{what}: {err}")),
               }
            }
            if callers.is_empty() {
               return Err("found neither".to_owned());
            }
            text_builder::install(&found, callers);
            hook(3, found.site, text_builder::on_color)?;
            Ok(format!(
               "{} names ({})",
               names.join(" and "),
               at(found.site)
            ))
         });
      place(&mut done, "reactors and poll results", found);
      let found = code.found("gradient", gradient::locate).and_then(|found| {
         gradient::install(&found);
         hook(8, found.line, gradient::on_line)?;
         hook(9, found.glyph, gradient::on_glyph)?;
         Ok(format!(
            "role gradients ({}, {})",
            at(found.line),
            at(found.glyph)
         ))
      });
      place(&mut done, "role gradients", found);
      Ok(if done.is_empty() {
         "found nothing to color in this Discord build".to_owned()
      } else {
         format!("coloring {}", done.join(", "))
      })
   })
}

/// Starts the library: keeps `api`, then hooks each place it colors that it
/// finds. Returns 0 when it started. Called again when the plugin loads again,
/// after Sunbird took every hook off.
///
/// # Safety
///
/// `api` is null or points to Sunbird's `Api` for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sunbird_native_init(api: *const Api) -> i32 {
   // SAFETY: Sunbird supplies the versioned table for this call.
   guard(-1, || unsafe { with_api(api, start) })
}

unsafe fn with_api(api: *const Api, start: impl FnOnce() -> Result<String, String>) -> i32 {
   if api.is_null() {
      return -2;
   }
   // SAFETY: every host table begins with the version.
   if unsafe { (*api).version } != ABI_VERSION {
      return -3;
   }
   // SAFETY: a version 1 `Api`, copied since it only lives for this call.
   *API.write().unwrap_or_else(PoisonError::into_inner) = Some(unsafe { *api });
   let (status, level, code) = match start() {
      Ok(status) => (status, Level::Info, 0),
      Err(err) => (err, Level::Error, -1),
   };
   log(level, &status);
   set_status(status);
   code
}

/// The text Sunbird passed an export, empty when it isn't UTF-8.
///
/// # Safety
///
/// `arg` is null or points to `len` readable bytes that outlive `'a`.
unsafe fn argument<'a>(arg: *const u8, len: usize) -> &'a str {
   if arg.is_null() {
      return "";
   }
   // SAFETY: as the caller says.
   std::str::from_utf8(unsafe { std::slice::from_raw_parts(arg, len) }).unwrap_or_default()
}

/// Answers an export with `text`.
///
/// # Safety
///
/// `reply` and `slot` are the ones Sunbird passed the export.
unsafe fn answer(reply: Reply, slot: *mut c_void, text: &str) {
   // SAFETY: Sunbird's `reply` copies the bytes before returning.
   unsafe { reply(slot, text.as_ptr(), text.len()) };
}

/// Answers what `sunbird_native_init` did, and how gradients drew since.
///
/// # Safety
///
/// `reply` and `slot` are the ones Sunbird passed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn status(_arg: *const u8, _len: usize, reply: Reply, slot: *mut c_void) {
   guard((), || {
      let status = STATUS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .clone();
      let text = format!("{status}; {}", gradient::stats());
      // SAFETY: Sunbird passed `reply` and `slot` for this call.
      unsafe { answer(reply, slot, &text) };
   });
}

/// Replaces every role's color: `arg` is `role:rrggbb,...`. Answers how many
/// it took.
///
/// # Safety
///
/// `arg` is null or points to `len` readable bytes, and `reply` and `slot` are
/// the ones Sunbird passed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn set_roles(arg: *const u8, len: usize, reply: Reply, slot: *mut c_void) {
   guard((), || {
      // SAFETY: as the caller says.
      let text = unsafe { argument(arg, len) };
      let answered = colors::set_roles(text).to_string();
      redraw();
      // SAFETY: as the caller says.
      unsafe { answer(reply, slot, &answered) };
   });
}

/// Answers `guild:user,...`, the members drawn since the last call whose
/// colors it doesn't have.
///
/// # Safety
///
/// `reply` and `slot` are the ones Sunbird passed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wanted(_arg: *const u8, _len: usize, reply: Reply, slot: *mut c_void) {
   guard((), || {
      // SAFETY: Sunbird passed `reply` and `slot` for this call.
      unsafe { answer(reply, slot, &colors::take_wanted()) };
   });
}

/// Adds members' colors: `arg` is `guild:user:rrggbb,...`, `0` for none,
/// after a `!` that forgets the rest first. Answers how many it took.
///
/// # Safety
///
/// `arg` is null or points to `len` readable bytes, and `reply` and `slot` are
/// the ones Sunbird passed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn set_members(arg: *const u8, len: usize, reply: Reply, slot: *mut c_void) {
   guard((), || {
      // SAFETY: as the caller says.
      let text = unsafe { argument(arg, len) };
      let (reset, text) = text
         .strip_prefix('!')
         .map_or((false, text), |rest| (true, rest));
      let answered = colors::set_members(text, reset).to_string();
      redraw();
      // SAFETY: as the caller says.
      unsafe { answer(reply, slot, &answered) };
   });
}

/// Sets the server whose channel is open, whose role colors mentions take:
/// `arg` is its id, `0` for none.
///
/// # Safety
///
/// `arg` is null or points to `len` readable bytes, and `reply` and `slot` are
/// the ones Sunbird passed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn set_guild(arg: *const u8, len: usize, reply: Reply, slot: *mut c_void) {
   guard((), || {
      // SAFETY: as the caller says.
      let text = unsafe { argument(arg, len) };
      if mentions::set_guild(colors::parse_id(text.as_bytes()).unwrap_or(0)) {
         redraw();
      }
      let answered = String::new();
      // SAFETY: as the caller says.
      unsafe { answer(reply, slot, &answered) };
   });
}

/// Replaces every gradient role's colors: `arg` is
/// `rrggbb:rrggbb[:rrggbb],...`, primary first. Answers how many it took.
///
/// # Safety
///
/// `arg` is null or points to `len` readable bytes, and `reply` and `slot` are
/// the ones Sunbird passed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn set_gradients(
   arg: *const u8,
   len: usize,
   reply: Reply,
   slot: *mut c_void,
) {
   guard((), || {
      // SAFETY: as the caller says.
      let text = unsafe { argument(arg, len) };
      let answered = colors::set_gradients(text).to_string();
      redraw();
      // SAFETY: as the caller says.
      unsafe { answer(reply, slot, &answered) };
   });
}

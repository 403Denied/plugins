//! Shows every message button as if Shift were held, as a Sunbird native
//! library the `show-all-message-buttons` plugin loads.
//!
//! Desktop Phoenix's message hover bar keeps Copy Message ID, Copy Link,
//! Configure, Mark Unread, Bookmark, Pin, Create Thread and Reply for when
//! Shift is held. `discord-desktop-chat`'s hover bar code asks one function for
//! them:
//!
//! ```text
//! fn(state: &RowState, shift: bool, copy_id: bool, no_bookmark: bool) -> Buttons
//! Buttons { extras: Vec<u8>, shift, quick_reactions, .., delete, more }   // 32 bytes, via x8
//! ```
//!
//! With `shift` set it fills `extras` with the kinds that apply to the message
//! (0 Copy Message ID through 7 Reply), drops the quick reactions, and puts
//! Delete in More's place where the message can be deleted. Without it,
//! `extras` stays empty.
//!
//! This hooks that function and always passes `shift`, as Vencord's plugin does
//! on the web, so the bar is the one Shift shows. Its render then draws, in
//! this order: the extras, Add Reaction, Edit, Reply, Forward, Create Thread,
//! View Thread, Mark as Official, Publish, and Delete or More, each where it
//! applies to the message.
//!
//! No symbol names the function, so it is found by its shape (see [`locate`]),
//! and nothing is hooked when that shape isn't there exactly once.

#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

mod code;
#[cfg(test)] mod tests;

use std::{
   collections::BTreeSet,
   ffi::c_void,
   mem,
   panic::AssertUnwindSafe,
   ptr,
   sync::{
      Mutex,
      PoisonError,
      RwLock,
      atomic::{
         AtomicPtr,
         Ordering,
      },
   },
};

use code::Code;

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

/// Hooks `target` through Sunbird, the original's entry landing in `slot`
/// before the jump goes live.
fn hook(target: usize, detour: *const (), slot: &'static AtomicPtr<c_void>) -> Result<(), String> {
   let api = api().ok_or("Sunbird's API is gone")?;
   if target == 0 || detour.is_null() {
      return Err("nothing to hook".to_owned());
   }
   // SAFETY: the caller vouches that `detour` has `target`'s signature and
   // reads its original from `slot`, a static `AtomicPtr` laid out as the
   // `*mut c_void` Sunbird writes.
   let status = unsafe {
      (api.hook)(
         api.context,
         std::ptr::with_exposed_provenance_mut(target),
         detour.cast_mut().cast(),
         slot.as_ptr(),
      )
   };
   if status == 0 {
      Ok(())
   } else {
      Err(format!("Sunbird refused to hook {target:#x} (see its log)"))
   }
}

/// The hover bar's buttons, as the hooked function returns them through `x8`.
/// Only its size matters here, so the detour returns exactly as much as
/// Phoenix's callers keep.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code, reason = "passed through whole")]
struct Buttons {
   /// A `Vec<u8>` of extra button kinds: capacity, pointer, length.
   extras: [usize; 3],
   /// Shift, quick reactions, two thread flags, Delete, More, and padding.
   flags:  [u8; 8],
}

const _: () = assert!(mem::size_of::<Buttons>() == 32);

type Build = unsafe extern "C" fn(
   state: *const c_void,
   shift: u32,
   copy_id: u32,
   no_bookmark: u32,
) -> Buttons;

/// The hooked function's original entry, which Sunbird writes before it
/// writes the jump.
static ORIGINAL: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

/// Builds the hover bar as if Shift were held.
unsafe extern "C" fn build(
   state: *const c_void,
   _shift: u32,
   copy_id: u32,
   no_bookmark: u32,
) -> Buttons {
   // SAFETY: Sunbird stored the original's entry in `ORIGINAL` before the hook
   // could run.
   let original: Build = unsafe { mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
   // SAFETY: the arguments Phoenix passed, with Shift set, which the function
   // takes.
   unsafe { original(state, 1, copy_id, no_bookmark) }
}

/// `movz wN, #imm` (32-bit, no shift): `(N, imm)`.
fn movz_w(word: u32) -> Option<(u32, u32)> {
   (word & 0xFFE0_0000 == 0x5280_0000).then_some((word & 31, (word >> 5) & 0xFFFF))
}

/// `strb wN, [base, #imm]`: `(N, imm)`.
fn strb(word: u32, base: u32) -> Option<(u32, u32)> {
   (word & 0xFFC0_03E0 == 0x3900_0000 | base << 5).then_some((word & 31, (word >> 10) & 0xFFF))
}

const SP: u32 = 31;
const X19: u32 = 19;

/// At `at`: `movz wN, #2; strb wN, [sp, #o]`, then the same for 3 to 7 at `o +
/// 2`, `o + 4`, .., each a few instructions on. It's the function lining up
/// `(kind, shown)` pairs for kinds 2 to 7 before it keeps the shown ones.
fn kinds_at(text: &[u32], at: usize) -> bool {
   let Some((reg, 2)) = movz_w(text[at]) else {
      return false;
   };
   let Some((stored, first)) = text.get(at + 1).and_then(|&word| strb(word, SP)) else {
      return false;
   };
   if stored != reg {
      return false;
   }
   let mut next = at + 2;
   for kind in 3..=7 {
      let want = first + 2 * (kind - 2);
      let found = (next..(next + 6).min(text.len().saturating_sub(1))).find(|&i| {
         matches!(movz_w(text[i]), Some((r, k)) if k == kind
            && strb(text[i + 1], SP) == Some((r, want)))
      });
      match found {
         Some(i) => next = i + 2,
         None => return false,
      }
   }
   true
}

/// `tbz w1, #0, ..`: the test of `shift`, its second argument.
fn tests_w1(word: u32) -> bool {
   word & 0xFFF8_001F == 0x3600_0001
}

/// The hover bar's button builder: the one function that lines up kinds 2 to 7
/// near its start, tests `shift` right away, and stores exactly the six flags
/// after the Vec in its result.
pub fn locate(image: &Code<'_>) -> Result<usize, String> {
   let text = &image.text[..];
   let flags = (0x18..=0x1D).collect::<BTreeSet<u32>>();
   let mut found = BTreeSet::new();
   for at in 0..text.len().saturating_sub(2) {
      if !kinds_at(text, at) {
         continue;
      }
      let Some((start, end)) = image.function_of(at) else {
         continue;
      };
      if at - start > 96
         || !text[start..(start + 16).min(end)]
            .iter()
            .any(|&word| tests_w1(word))
      {
         continue;
      }
      let stored = text[start..end]
         .iter()
         .filter_map(|&word| strb(word, X19).map(|(_, offset)| offset))
         .collect::<BTreeSet<_>>();
      if stored == flags {
         found.insert(image.addr(start));
      }
   }
   match found.len() {
      1 => Ok(found.into_iter().next().unwrap_or_default()),
      0 => Err("the hover bar's button builder isn't in this Discord build".to_owned()),
      n => {
         Err(format!(
            "{n} functions look like the hover bar's button builder"
         ))
      },
   }
}

fn start() -> Result<String, String> {
   let (target, at) = code::running(|code| {
      code
         .found("hover_bar", locate)
         .map(|target| (target, code.offset(target)))
   })?;
   hook(target, build as *const (), &ORIGINAL)?;
   Ok(format!("showing the Shift hover bar (builder at {at:#x})"))
}

/// Starts the library: keeps `api`, then finds the hover bar's button builder
/// and hooks it. Returns 0 when it started. Called again when the plugin loads
/// again, after Sunbird took every hook off.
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

/// Answers an export with `text`.
///
/// # Safety
///
/// `reply` and `slot` are the ones Sunbird passed the export.
unsafe fn answer(reply: Reply, slot: *mut c_void, text: &str) {
   // SAFETY: Sunbird's `reply` copies the bytes before returning.
   unsafe { reply(slot, text.as_ptr(), text.len()) };
}

/// Answers what `sunbird_native_init` did.
///
/// # Safety
///
/// `reply` and `slot` are the ones Sunbird passed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn status(_arg: *const u8, _len: usize, reply: Reply, slot: *mut c_void) {
   guard((), || {
      let text = STATUS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .clone();
      // SAFETY: Sunbird passed `reply` and `slot` for this call.
      unsafe { answer(reply, slot, &text) };
   });
}

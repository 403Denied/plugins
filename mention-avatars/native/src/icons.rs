//! Role icons in role mentions, and avatars in user mentions.
//!
//! Phoenix lays a message's mentions out as text with inline boxes: each box is
//! a 0x98-byte item that a mention pushes into its text element. With Discord's
//! "Show role colors next to names", a role mention pushes a `role-mention-dot`
//! box, a quad in the role's color. This hooks the push and, for a role with an
//! icon, turns that dot into an image box showing the icon, the way channel
//! mentions show a server's icon.
//!
//! An inline box, as far as it matters here:
//!
//! - `0x00`: what it shows, `5` an image whose source is the string at `0x08`
//!   (a URL, or a path to one of Discord's own assets), `9` a quad in the color
//!   at `0x0c`
//! - `0x08`: the string, a tag byte (`0x18` for a `&'static str`), pointer at
//!   `0x10`, length at `0x18`
//! - `0x38`: an optional label, tag byte `0xff` for none
//! - `0x50`: the element id, tagged like the string at `0x08`
//! - `0x68`: where in the text it sits
//! - `0x70`: an optional background color, `0` for none
//! - `0x84`: its size
//! - `0x88`: the gap after it
//! - `0x8c`: how far it's raised
//! - `0x94`: its corner radius

use std::{
   cell::Cell,
   collections::HashMap,
   sync::{
      OnceLock,
      PoisonError,
      RwLock,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
};

use crate::{
   locate::Found,
   stub::Context,
};

/// What the mention's frame holds at the join: its text element, 0xa8 bytes.
const ELEMENT_SIZE: usize = 0xA8;

const DOT_ID: &[u8] = b"role-mention-dot";
const ICON_ID: &str = "role-mention-icon";
const AVATAR_ID: &str = "user-mention-avatar";
/// A mention's kind, at 0x10 in it.
const USER_MENTION: u64 = 6;
const ROLE_MENTION: u64 = 7;
/// A hash for the role icon URL Phoenix builds for an avatar: long enough that
/// the avatar's URL fits in its place.
const PLACEHOLDER_HASH: &str = "00000000000000000000000000000000";
const NONE: u8 = 0xFF;
const STATIC_STR: u8 = 0x18;
const LOADED_IMAGE: u64 = 4;
const QUAD: u64 = 9;
const SIZE: f32 = 16.0;

static AVATARS_DRAWN: AtomicU64 = AtomicU64::new(0);

/// Where [`locate`] found everything, once `install` has.
static FOUND: OnceLock<Found> = OnceLock::new();
static SWAPPED: AtomicU64 = AtomicU64::new(0);
static SEEN: AtomicU64 = AtomicU64::new(0);
static LAST_ROLE: AtomicU64 = AtomicU64::new(0);

thread_local! {
   /// Whether the mention being built pushed its dot, which the join reads:
   /// Discord reaches the join by several paths that skip the dot.
   static DOT_PUSHED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy)]
enum Icon {
   /// An uploaded icon: its hash, and its URL.
   Image {
      hash: &'static str,
      url:  &'static str,
   },
   /// A unicode emoji, which Phoenix draws from its own emoji images.
   Emoji(&'static str),
}

/// Each role's icon. The strings live as long as the process: Phoenix keeps
/// what it's given, and a `&'static str` is a string it never frees.
static ICONS: RwLock<Option<HashMap<u64, Icon>>> = RwLock::new(None);
/// Each user's avatar: the hash Phoenix builds a URL with, and the URL that
/// replaces it.
static AVATARS: RwLock<Option<HashMap<u64, (&'static str, &'static str)>>> = RwLock::new(None);
/// Every string handed out, so one sent again reuses its string instead of
/// leaking another.
static STRINGS: RwLock<Option<HashMap<String, &'static str>>> = RwLock::new(None);

/// Hooks what `found` names. A reload finds the same code again, so the first
/// `found` stays.
pub fn install(found: Found) -> Result<(), String> {
   let found = *FOUND.get_or_init(|| found);
   crate::hook(1, found.server_icon_url, on_server_icon_url)?;
   crate::hook(0, found.push, on_push)?;
   crate::hook(2, found.join, on_join)
}

/// Replaces the table with `"role:hash,..."`. Returns how many it took.
pub fn set_icons(text: &str) -> usize {
   let mut strings = STRINGS.write().unwrap_or_else(PoisonError::into_inner);
   let strings = strings.get_or_insert_with(HashMap::new);
   let mut keep = |text: String| {
      *strings
         .entry(text.clone())
         .or_insert_with(|| Box::leak(text.into_boxed_str()))
   };
   let mut icons = HashMap::new();
   for entry in text.split(',') {
      let Some((id, hash)) = entry.split_once(':') else {
         continue;
      };
      let Ok(id) = id.parse::<u64>() else {
         continue;
      };
      if let Some(hex) = hash.strip_prefix('u') {
         let bytes: Option<Vec<u8>> = (0..hex.len() / 2)
            .map(|i| {
               hex.get(i * 2..i * 2 + 2)
                  .and_then(|b| u8::from_str_radix(b, 16).ok())
            })
            .collect();
         if let Some(emoji) = bytes
            .and_then(|b| String::from_utf8(b).ok())
            .filter(|e| !e.is_empty() && e.len() <= 64)
         {
            icons.insert(id, Icon::Emoji(keep(emoji)));
         }
         continue;
      }
      if hash.is_empty() || !hash.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
         continue;
      }
      let url = keep(format!(
         "https://cdn.discordapp.com/role-icons/{id}/{hash}.webp?size=64&quality=lossless"
      ));
      icons.insert(id, Icon::Image {
         hash: keep(hash.to_owned()),
         url,
      });
   }
   let count = icons.len();
   *ICONS.write().unwrap_or_else(PoisonError::into_inner) = Some(icons);
   count
}

/// Adds `"user:hash,..."` to the avatars, an empty hash for a default avatar.
/// Returns how many it took.
pub fn set_avatars(text: &str) -> usize {
   let mut strings = STRINGS.write().unwrap_or_else(PoisonError::into_inner);
   let strings = strings.get_or_insert_with(HashMap::new);
   let mut keep = |text: String| {
      *strings
         .entry(text.clone())
         .or_insert_with(|| Box::leak(text.into_boxed_str()))
   };
   let mut avatars = AVATARS.write().unwrap_or_else(PoisonError::into_inner);
   let avatars = avatars.get_or_insert_with(HashMap::new);
   let mut count = 0;
   for entry in text.split(',') {
      let Some((id, hash)) = entry.split_once(':') else {
         continue;
      };
      let Ok(id) = id.parse::<u64>() else {
         continue;
      };
      if hash.len() > 64 || !hash.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
         continue;
      }
      let (hash, url) = if hash.is_empty() {
         (
            PLACEHOLDER_HASH,
            format!(
               "https://cdn.discordapp.com/embed/avatars/{}.png",
               (id >> 22) % 6
            ),
         )
      } else {
         let placeholder = if hash.len() < PLACEHOLDER_HASH.len() {
            PLACEHOLDER_HASH
         } else {
            hash
         };
         (
            placeholder,
            format!("https://cdn.discordapp.com/avatars/{id}/{hash}.webp?size=64"),
         )
      };
      avatars.insert(id, (keep(hash.to_owned()), keep(url)));
      count += 1;
   }
   count
}

fn avatar(user: u64) -> Option<(&'static str, &'static str)> {
   AVATARS
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .and_then(|avatars| avatars.get(&user).copied())
}

fn icon(role: u64) -> Option<Icon> {
   ICONS
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .and_then(|icons| icons.get(&role).copied())
}

/// The server icon URL builder, asked for one of the images this library made:
/// for a role, builds the role icon's URL instead, from the same arguments. For
/// a user, builds that, then writes the avatar's URL, which is shorter, over it
/// and returns.
fn on_server_icon_url(ctx: &mut Context) {
   let Some(found) = FOUND.get() else {
      return;
   };
   if matches!(icon(ctx.x[1]), Some(Icon::Image { .. })) {
      ctx.jump = found.role_icon_url as u64;
      return;
   }
   let Some((_, url)) = avatar(ctx.x[1]) else {
      return;
   };
   let out = ctx.x[8] as *mut usize;
   // SAFETY: the builder's own arguments, passed on as it got them; it writes
   // its result to `x8`, which the caller made room for.
   unsafe { call_url(found.role_icon_url, &ctx.x) };
   // The result holds the URL as a pointer and length among its first words:
   // overwrite it. SAFETY: the result just written, read only where it points
   // at the URL it built.
   unsafe {
      for at in 0..3 {
         let (ptr, len) = (out.add(at).read(), out.add(at + 1).read());
         if ptr < 0x1_0000 || len < url.len() || len > 512 {
            continue;
         }
         if std::slice::from_raw_parts(ptr as *const u8, 8) != b"https://" {
            continue;
         }
         std::ptr::copy_nonoverlapping(url.as_ptr(), ptr as *mut u8, url.len());
         out.add(at + 1).write(url.len());
         break;
      }
   }
   ctx.jump = ctx.x[30];
}

/// Calls a URL builder with `x0`..`x5` and `x8` as `regs` has them.
///
/// # Safety
///
/// `f` takes those registers as its arguments, and `x8` has room for its
/// result.
unsafe fn call_url(f: usize, regs: &[u64]) {
   // SAFETY: as the caller says; the call follows the C ABI.
   unsafe {
      core::arch::asm!(
         "blr {f}",
         f = in(reg) f,
         inout("x0") regs[0] => _,
         inout("x1") regs[1] => _,
         inout("x2") regs[2] => _,
         inout("x3") regs[3] => _,
         inout("x4") regs[4] => _,
         inout("x5") regs[5] => _,
         inout("x8") regs[8] => _,
         clobber_abi("C"),
      );
   }
}

/// A Rust `String`, as Phoenix passes one. With no capacity, dropping it frees
/// nothing.
#[repr(C)]
struct RustString {
   cap: usize,
   ptr: *const u8,
   len: usize,
}

/// Calls `f(x0, x1, x2, s0)` with its result written to `x8`.
///
/// # Safety
///
/// `f` takes those arguments, and `x8` has room for its result.
unsafe fn call(f: usize, x0: usize, x1: u64, x2: usize, s0: f32, x8: *mut u8) {
   // SAFETY: as the caller says; the call follows the C ABI.
   unsafe {
      core::arch::asm!(
         "blr {f}",
         f = in(reg) f,
         inout("x0") x0 => _,
         inout("x1") x1 => _,
         inout("x2") x2 => _,
         inout("s0") s0 => _,
         inout("x8") x8 => _,
         clobber_abi("C"),
      );
   }
}

/// The CDN settings the mention's caller uses, if they look right: a `String`
/// URL first.
fn cdn_settings(found: &Found, sp: usize) -> Option<usize> {
   // SAFETY: `sp` is the caller's live stack pointer.
   let context = unsafe { ((sp + found.context_slot) as *const usize).read() };
   if context < 0x1_0000 {
      return None;
   }
   let settings = context + found.cdn_settings;
   // SAFETY: the context Phoenix keeps there for the mention's caller.
   let (ptr, len) = unsafe {
      (
         ((settings + 8) as *const usize).read(),
         ((settings + 16) as *const usize).read(),
      )
   };
   if ptr < 0x1_0000 || !(8..256).contains(&len) {
      return None;
   }
   // SAFETY: the URL `String`'s bytes.
   let head = unsafe { std::slice::from_raw_parts(ptr as *const u8, 8) };
   (head == b"https://").then_some(settings)
}

pub fn stats() -> String {
   format!(
      "dots seen {}, icons drawn {}, avatars drawn {}, last role {}",
      SEEN.load(Ordering::Relaxed),
      SWAPPED.load(Ordering::Relaxed),
      AVATARS_DRAWN.load(Ordering::Relaxed),
      LAST_ROLE.load(Ordering::Relaxed)
   )
}

/// At the start of the push: `x1` is the box, `x30` where it returns to, and
/// the caller's mention in `found.mention`, its role id at `0x20`.
fn on_push(ctx: &mut Context) {
   let Some(found) = FOUND.get() else {
      return;
   };
   if ctx.x[30] as usize != found.dot_return {
      return;
   }
   DOT_PUSHED.set(true);
   if ctx.x[1] == 0 {
      return;
   }
   let item = ctx.x[1] as *mut u8;
   // SAFETY: the caller passes a live 0x98-byte box, built on its own stack.
   let bytes = unsafe { std::slice::from_raw_parts_mut(item, 0x98) };
   let word = |bytes: &[u8], off: usize| {
      u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap_or_default())
   };
   if word(bytes, 0) != QUAD
      || bytes[0x50] != STATIC_STR
      || word(bytes, 0x60) != DOT_ID.len() as u64
   {
      return;
   }
   // SAFETY: a tagged `&'static str`, as the check above found.
   let id = unsafe { std::slice::from_raw_parts(word(bytes, 0x58) as *const u8, DOT_ID.len()) };
   if id != DOT_ID {
      return;
   }
   SEEN.fetch_add(1, Ordering::Relaxed);
   let mention = ctx.x.get(found.mention).copied().unwrap_or_default() as usize;
   if mention == 0 {
      return;
   }
   // SAFETY: the dot is built for the mention in that register, live in the
   // caller.
   let role = unsafe { (mention as *const u64).add(4).read() };
   LAST_ROLE.store(role, Ordering::Relaxed);
   let Some(content) = icon_content(found, ctx.sp(), role) else {
      return;
   };
   bytes[..0x38].copy_from_slice(&content);
   place(bytes, 0.0);
   SWAPPED.fetch_add(1, Ordering::Relaxed);
}

/// What an icon box shows for `role`: the first 0x38 bytes of a box, as a
/// channel mention's server icon has them: an image (kind `4` and its loader),
/// then a string naming it.
fn icon_content(found: &Found, sp: usize, role: u64) -> Option<[u8; 0x38]> {
   match icon(role)? {
      Icon::Image { hash, url } => image_content(found, sp, role, hash, url),
      Icon::Emoji(emoji) => emoji_content(found, emoji),
   }
}

/// An image box's content for `id`, through the server icon's loader: `hash` is
/// what the URL builder gets, `url` the image's URL.
fn image_content(
   found: &Found,
   sp: usize,
   id: u64,
   hash: &'static str,
   url: &'static str,
) -> Option<[u8; 0x38]> {
   let mut image = [0u64; 4];
   let settings = cdn_settings(found, sp)?;
   // Room for the settings' clone, which has grown between builds (0x70 bytes,
   // then 0x90).
   let mut cdn = [0u64; 0x40];
   let hash = RustString {
      cap: 0,
      ptr: hash.as_ptr(),
      len: hash.len(),
   };
   // SAFETY: Phoenix's own calls, as the channel mention's server icon makes
   // them; `cdn` is moved into the second, and `hash` has no capacity to free.
   unsafe {
      call(
         found.clone_cdn,
         settings,
         0,
         0,
         0.0,
         cdn.as_mut_ptr().cast(),
      );
      call(
         found.server_icon,
         cdn.as_ptr() as usize,
         id,
         (&raw const hash) as usize,
         SIZE,
         image.as_mut_ptr().cast(),
      );
   }
   content_of(image, url)
}

fn emoji_content(found: &Found, emoji: &'static str) -> Option<[u8; 0x38]> {
   let mut image = [0u64; 4];
   // SAFETY: Phoenix's call, as the member list's role icon makes it. It writes
   // 0x18 bytes.
   unsafe {
      call(
         found.emoji_image,
         emoji.as_ptr() as usize,
         emoji.len() as u64,
         0,
         SIZE,
         image.as_mut_ptr().cast(),
      )
   };
   content_of(image, emoji)
}

/// The first 0x38 bytes of a box showing `image`, named `name`.
fn content_of(image: [u64; 4], name: &'static str) -> Option<[u8; 0x38]> {
   if image[0] != LOADED_IMAGE {
      return None;
   }
   let mut content = [0u8; 0x38];
   for (i, word) in image.iter().enumerate() {
      content[i * 8..i * 8 + 8].copy_from_slice(&word.to_le_bytes());
   }
   content[0x20] = STATIC_STR;
   content[0x28..0x30].copy_from_slice(&(name.as_ptr() as u64).to_le_bytes());
   content[0x30..0x38].copy_from_slice(&(name.len() as u64).to_le_bytes());
   Some(content)
}

/// Sizes the box like a channel mention's server icon, with no background.
fn place(bytes: &mut [u8], radius: f32) {
   bytes[0x70..0x84].fill(0);
   for (off, value) in [
      (0x84, SIZE),
      (0x88, 3.0),
      (0x8C, 0.0),
      (0x90, 3.2),
      (0x94, radius),
   ] {
      bytes[off..off + 4].copy_from_slice(&f32::to_le_bytes(value));
   }
}

/// Where the dot code and the code that skips it meet: when no dot was drawn,
/// adds the role's icon to the mention's text element.
fn on_join(ctx: &mut Context) {
   let Some(found) = FOUND.get() else {
      return;
   };
   if DOT_PUSHED.take() {
      return;
   }
   let sp = ctx.sp();
   let mention = ctx.x.get(found.mention).copied().unwrap_or_default() as usize;
   if mention == 0 {
      return;
   }
   // SAFETY: the mention in its register, live in the caller: its kind at 0x10,
   // then a user's id at 0x18 or a role's at 0x20.
   let [kind, user, role] = unsafe { [2, 3, 4].map(|i| (mention as *const u64).add(i).read()) };
   let (content, id, radius) = match kind {
      ROLE_MENTION if icon(role).is_some() => (icon_content(found, sp, role), ICON_ID, 0.0),
      USER_MENTION => {
         let Some((hash, url)) = avatar(user) else {
            return;
         };
         (
            image_content(found, sp, user, hash, url),
            AVATAR_ID,
            SIZE / 2.0,
         )
      },
      _ => return,
   };
   let Some(content) = content else {
      return;
   };
   let mut item = [0u8; 0x98];
   item[..0x38].copy_from_slice(&content);
   item[0x38] = NONE;
   item[0x50] = STATIC_STR;
   item[0x58..0x60].copy_from_slice(&(id.as_ptr() as u64).to_le_bytes());
   item[0x60..0x68].copy_from_slice(&(id.len() as u64).to_le_bytes());
   place(&mut item, radius);
   let element = (sp + found.element) as *mut u8;
   let mut out = [0u8; ELEMENT_SIZE];
   // SAFETY: Phoenix's push, as the dot code makes it: the element is moved in
   // and comes back in `out`, which goes back where it was.
   unsafe {
      call(
         found.push,
         element as usize,
         item.as_ptr() as u64,
         0,
         0.0,
         out.as_mut_ptr(),
      );
      std::ptr::copy_nonoverlapping(out.as_ptr(), element, ELEMENT_SIZE);
   }
   if id == AVATAR_ID {
      &AVATARS_DRAWN
   } else {
      &SWAPPED
   }
   .fetch_add(1, Ordering::Relaxed);
}

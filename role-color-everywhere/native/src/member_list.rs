//! Role colors on the member list's role headers, like "Moderators" over its
//! members.
//!
//! The member list's host renders each row: a row whose first byte is 0 is a
//! group header, which keeps the group's id as a `String` (`"online"`,
//! `"offline"`, or a role id). For a header it calls the header's builder, the
//! function using `CHANNEL_MEMBERS_A11Y_LABEL`, with a pointer into the row in
//! `x2`, then reads the id for the header's element id:
//!
//! ```text
//! ldrb w8, [x27]            ; the row's kind, 0 for a header
//! cbz  w8, header
//! ...
//! mov  x8, x27
//! ldr  x9, [x8, #0x8]!
//! add  x2, x8, #0x38        ; row + 0x40
//! bl   header_builder
//! ldp  x20, x22, [x27, #0x58]
//! ```
//!
//! Other lists call the builder the same way, so its entry is hooked: it notes
//! the group id of the row `x2` points into.
//!
//! The builder loads the label's text color from the theme, `0xRRGGBBAA`,
//! spills it, and later passes it in `w1` to the label's builder:
//!
//! ```text
//! ldr  w8, [x8, #0x1fc]     ; the theme's color for group labels
//! str  w8, [sp, #0xc]
//! ...
//! ldr  w1, [sp, #0xc]
//! bl   label                ; <- hooked: w1 becomes the role's color
//! ```
//!
//! The color colors the whole label, its count included.

use crate::{
   a64,
   code::Code,
   colors,
   stub::Context,
};

/// What [`locate`] found.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Found {
   /// The header builder's first instruction.
   pub builder:    usize,
   /// Where in the row the builder's `x2` points.
   pub arg:        usize,
   /// Where the group id's pointer is in a header row, its length just after.
   pub id_ptr:     usize,
   /// The builder's call taking the label's color in `w1`.
   pub color_site: usize,
}

const A11Y: &[u8] = b"CHANNEL_MEMBERS_A11Y_LABEL";
/// How far past its call to the builder the host reads the group id.
const ID_REACH: usize = 8;

/// The nearest `ldr wR, [xB, #o]` before `at` that is spilled at once to the
/// stack: a color read from the theme. Returns the spill.
pub fn color_spill(text: &[u32], at: usize, reach: usize) -> Option<usize> {
   (at.saturating_sub(reach)..at).rev().find(|&i| {
      matches!((a64::ldr_w(text[i]), a64::str_w(text[i + 1])),
         (Some((loaded, base, _)), Some((spilled, a64::SP, _))) if loaded == spilled && base != a64::SP)
   }).map(|i| i + 1)
}

pub fn locate(image: &Code<'_>) -> Result<Found, String> {
   let text = &image.text[..];
   let mut builders: Vec<_> = image
      .refs_to(&image.find_bytes(A11Y))
      .into_iter()
      .filter_map(|at| image.function_of(at))
      .collect();
   builders.sort_unstable();
   builders.dedup();
   let mut found = Vec::new();
   for (start, end) in builders {
      let Some(color_site) = label_color(text, start, end) else {
         continue;
      };
      let rows: Vec<_> = image
         .call_sites(start)
         .into_iter()
         .filter_map(|call| header_row(image, call))
         .collect();
      let [(arg, id_ptr)] = rows[..] else {
         continue;
      };
      if a64::x17_free(text, start) && a64::x17_free(text, color_site) {
         found.push(Found {
            builder: image.addr(start),
            arg,
            id_ptr,
            color_site: image.addr(color_site),
         });
      }
   }
   match found.len() {
      1 => Ok(found.remove(0)),
      0 => Err("the member list's role headers aren't in this Discord build".to_owned()),
      n => {
         Err(format!(
            "{n} places look like the member list's role headers"
         ))
      },
   }
}

/// The call in `start..end` passed a color from the theme in `w1`: the color
/// loaded and spilled (`ldr wC, [xB, #o]; str wC, [sp, #S]`), then reloaded
/// into `w1` (`ldr w1, [sp, #S]`) just before a call.
fn label_color(text: &[u32], start: usize, end: usize) -> Option<usize> {
   let mut sites = Vec::new();
   for i in start..end.saturating_sub(1) {
      let (Some((loaded, base, _)), Some((spilled, a64::SP, slot))) =
         (a64::ldr_w(text[i]), a64::str_w(text[i + 1]))
      else {
         continue;
      };
      if loaded != spilled || base == a64::SP {
         continue;
      }
      sites.extend(
         (i + 2..end.saturating_sub(1))
            .filter(|&j| {
               matches!(a64::ldr_w(text[j]), Some((1, a64::SP, off)) if off == slot)
                  && a64::is_call(text[j + 1])
            })
            .map(|j| j + 1),
      );
   }
   sites.sort_unstable();
   sites.dedup();
   match sites[..] {
      [one] => Some(one),
      _ => None,
   }
}

/// At a call to the header's builder, where in the row `x2` points and where
/// the row's group id's pointer is: the host tested the row's kind (`ldrb wT,
/// [xR]`), made `x2` from it (`add x2, xA, #k`, `xA` a copy of the row that
/// `ldr xT, [xA, #s]!` may have moved on), and right after the call reads the
/// id (`ldp xP, xL, [xR, #o]`).
fn header_row(image: &Code<'_>, call: usize) -> Option<(usize, usize)> {
   let text = &image.text[..];
   let (start, end) = image.function_of(call)?;
   let (_, _, row, offset) = (call + 1..(call + ID_REACH).min(end))
      .find_map(|i| a64::ldp_x(text[i]))
      .filter(|&(_, _, base, _)| (19..=28).contains(&base))?;
   let tests_kind =
      (start..call).any(|i| text[i] & 0xFFFF_FC00 == 0x3940_0000 && (text[i] >> 5) & 31 == row);
   if !tests_kind {
      return None;
   }
   let made = a64::last_write(text, start, call, 2)?;
   let (_, mut from, mut arg) = a64::add_imm(text[made]).filter(|&(_, from, _)| from != a64::SP)?;
   let mut at = made;
   while from != row {
      let copy = a64::last_write(text, start, at, from)?;
      let (_, copied) = a64::mov_x(text[copy])?;
      // `ldr xT, [xA, #s]!` moves `xA` on without counting as a write.
      for &word in &text[copy + 1..at] {
         if word & 0xFFE0_0C00 == 0xF840_0C00 && (word >> 5) & 31 == from {
            let step = i64::from(((word >> 12) & 0x1FF) as i32) << 55 >> 55;
            arg = arg.checked_add_signed(step)?;
         }
      }
      (at, from) = (copy, copied);
   }
   Some((usize::try_from(arg).ok()?, usize::try_from(offset).ok()?))
}

static ID_AT: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();

thread_local! {
   /// The group id of the header being built on this thread.
   static HEADER_ID: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
}

pub fn install(found: &Found) {
   let _ = ID_AT.set((found.arg, found.id_ptr));
}

/// At the header builder's entry: note the group id of the row `x2` points
/// into.
pub fn on_header(ctx: &mut Context) {
   let Some(&(arg, id_ptr)) = ID_AT.get() else {
      return;
   };
   let row = (ctx.x[2] as usize).wrapping_sub(arg);
   if row < 0x1_0000 {
      HEADER_ID.set(None);
      return;
   }
   // SAFETY: the header row the caller points `x2` into, which it reads the
   // id of after this call.
   let (tag, ptr, len) = unsafe {
      (
         *(row as *const u8),
         *((row + id_ptr) as *const usize),
         *((row + id_ptr + 8) as *const usize),
      )
   };
   HEADER_ID.set((tag == 0).then_some((ptr, len)));
}

/// At the label's color: the role's, for a role's header.
pub fn on_label_color(ctx: &mut Context) {
   let Some((ptr, len)) = HEADER_ID.take() else {
      return;
   };
   if ptr < 0x1_0000 || !(1..=20).contains(&len) {
      return;
   }
   // SAFETY: the row's group id `String`, which the host still holds.
   let id = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
   if let Some(role) = colors::parse_id(id)
      && let Some(rgb) = colors::role(role)
   {
      ctx.x[1] = colors::rgba(rgb, ctx.x[1]);
   }
}

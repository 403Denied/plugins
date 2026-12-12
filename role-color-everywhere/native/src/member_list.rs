//! Role colors on the member list's role headers, like "Moderators" over its
//! members.
//!
//! The member list's row renderer (`discord-desktop-channel-members`, the
//! function Sunbird's `rows::member_row` finds) takes the row as its first
//! argument. A row whose first byte is 0 is a group header, which keeps the
//! group's id as a `String` (`"online"`, `"offline"`, or a role id). Before it
//! builds the `member-group-label` element, the renderer loads the label's text
//! color from the theme, `0xRRGGBBAA` in a `w` register, and spills it:
//!
//! ```text
//! ldr  w20, [x9]            ; the theme's color for group labels
//! str  w20, [sp, #0x970]    ; <- hooked: w20 becomes the role's color
//! ...
//! adrp x1, "member-group-label"@PAGE
//! ```
//!
//! The renderer copies its row into a callee-saved register at entry and keeps
//! it there past the spill, so the spill alone is hooked: it reads the row from
//! that register and swaps the color for the role's, which then colors the
//! whole label, its count included. (Sunbird hooks the renderer's entry itself,
//! and ShadowHook takes one hook per address.)

use crate::{
   a64,
   code::Code,
   colors,
   stub::Context,
};

/// What [`locate`] found.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Found {
   /// The register the renderer keeps its row in.
   pub row_reg:   u32,
   /// The spill of the label's color.
   pub site:      usize,
   /// The `w` register holding the color there.
   pub color_reg: u32,
   /// Where the group id's pointer and length are in a header row.
   pub id_ptr:    usize,
   pub id_len:    usize,
}

const LABEL: &[u8] = b"member-group-label";
/// How far before the label's id the color is loaded.
const REACH: usize = 64;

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
   let refs = image.refs_to(&image.find_bytes(LABEL));
   let mut found = Vec::new();
   for at in refs {
      let Some(site) = color_spill(text, at, REACH) else {
         continue;
      };
      let Some((start, end)) = image.function_of(site) else {
         continue;
      };
      let Some((color_reg, ..)) = a64::str_w(text[site]) else {
         continue;
      };
      // The row is the first argument, kept in a callee-saved register that
      // nothing writes again before the spill.
      let Some((kept, row)) = (start..(start + 24).min(end)).find_map(|i| {
         a64::mov_x(text[i])
            .filter(|&(_, from)| from == 0)
            .map(|(to, _)| (i, to))
      }) else {
         continue;
      };
      if !(19..=28).contains(&row) || a64::last_write(text, kept + 1, site, row).is_some() {
         continue;
      }
      // The group id: `add xT, row, #s` (the `String`) and then `ldp xP, xL,
      // [row, #s + 8]` (its pointer and length), as the header's own branch
      // starts.
      let id = (start..site).find_map(|i| {
         let (_, _, base, offset) = a64::ldp_x(text[i]).filter(|&(_, _, base, _)| base == row)?;
         let offset = usize::try_from(offset).ok()?;
         let string = offset.checked_sub(8)?;
         text[i.saturating_sub(4)..i]
            .iter()
            .any(|&word| matches!(a64::add_imm(word), Some((_, from, imm)) if from == base && imm == string as u64))
            .then_some(offset)
      });
      let Some(id_ptr) = id else {
         continue;
      };
      if !a64::x17_free(text, site) {
         continue;
      }
      found.push(Found {
         row_reg: row,
         site: image.addr(site),
         color_reg,
         id_ptr,
         id_len: id_ptr + 8,
      });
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

static LAYOUT: std::sync::OnceLock<(u32, u32, usize, usize)> = std::sync::OnceLock::new();

pub fn install(found: &Found) {
   let _ = LAYOUT.set((found.row_reg, found.color_reg, found.id_ptr, found.id_len));
}

/// At the label's color: the role's, for a role's header.
pub fn on_color(ctx: &mut Context) {
   let Some(&(row_reg, color_reg, id_ptr, id_len)) = LAYOUT.get() else {
      return;
   };
   let row = ctx.x[row_reg as usize];
   if row == 0 {
      return;
   }
   // SAFETY: the renderer took `row` as its row, which it reads the same way on
   // this branch (only a group header reaches it).
   let (tag, ptr, len) = unsafe {
      (
         *(row as *const u8),
         *((row as usize + id_ptr) as *const *const u8),
         *((row as usize + id_len) as *const usize),
      )
   };
   if tag != 0 || ptr.is_null() || !(1..=20).contains(&len) {
      return;
   }
   // SAFETY: the id `String`'s bytes.
   let id = unsafe { std::slice::from_raw_parts(ptr, len) };
   let Some(role) = colors::parse_id(id) else {
      return;
   };
   if let Some(rgb) = colors::role(role)
      && let Some(reg) = ctx.x.get_mut(color_reg as usize)
   {
      *reg = colors::rgba(rgb, *reg);
   }
}

/// The plain role headers (no icon), which the list builds in a function of
/// their own: from a header row (`ldrb wT, [xRow]; cbz wT, header`) it reads
/// the group id (`ldp xP, xL, [xRow, #s]`) and spills it (`stp xP, xL, [sp,
/// #o]`); later it loads the label's color from the theme into `w1` and calls
/// the label's builder with it.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Plain {
   /// The spill of the group id, and its pointer and length registers.
   pub id_site:    usize,
   pub id_ptr:     u32,
   pub id_len:     u32,
   /// The call taking the label's color in `w1`.
   pub color_site: usize,
}

const A11Y: &[u8] = b"CHANNEL_MEMBERS_A11Y_LABEL";

pub fn locate_plain(image: &Code<'_>) -> Result<Plain, String> {
   let text = &image.text[..];
   let mut found = Vec::new();
   let mut functions: Vec<_> = image
      .refs_to(&image.find_bytes(A11Y))
      .into_iter()
      .filter_map(|at| image.function_of(at))
      .collect();
   functions.sort_unstable();
   functions.dedup();
   for (start, end) in functions {
      // The header branch and the id it spills.
      let id = (start..end.saturating_sub(1)).find_map(|i| {
         let word = text[i];
         // `ldrb wT, [xR]`, then `cbz wT, header`.
         if word & 0xFFFF_FC00 != 0x3940_0000 {
            return None;
         }
         let (tag, row) = (word & 31, (word >> 5) & 31);
         let next = text[i + 1];
         if next & 0xFF00_001F != 0x3400_0000 | tag {
            return None;
         }
         let imm = ((next >> 5) & 0x7_FFFF) as i64;
         let imm = if imm & (1 << 18) != 0 {
            imm - (1 << 19)
         } else {
            imm
         };
         let header = usize::try_from(i as i64 + 1 + imm).ok()?;
         // The row, or the register the function copied it to just before.
         let copy = text[i.saturating_sub(2)..i].iter().find_map(|&w| {
            a64::mov_x(w)
               .filter(|&(_, from)| from == row)
               .map(|(to, _)| to)
         });
         let (ptr, len, ..) = (header..(header + 4).min(end)).find_map(|j| {
            a64::ldp_x(text[j]).filter(|&(_, _, base, _)| base == row || Some(base) == copy)
         })?;
         let spill = (header..(header + 16).min(end)).find(
            |&j| matches!(a64::stp_x(text[j]), Some((p, l, a64::SP, _)) if p == ptr && l == len),
         )?;
         Some((spill, ptr, len))
      });
      let Some((id_site, id_ptr, id_len)) = id else {
         continue;
      };
      // The label's color: the theme picked (`cbz x9`, `cmp x9, #2`, branches
      // to the load), then `ldr w1, [xT, #o]` passed straight to a call.
      let mut targets = Vec::new();
      for j in id_site..end {
         if text[j] != 0xF100_093F {
            // cmp x9, #2
            continue;
         }
         for k in j.saturating_sub(2)..(j + 4).min(end) {
            targets.extend(branch_target(text, k));
         }
      }
      let mut colors: Vec<_> = targets
         .into_iter()
         .flat_map(|t| [t, t + 1])
         .filter(|&i| {
            i + 1 < end
               && matches!(a64::ldr_w(text[i]), Some((1, base, _)) if base != a64::SP)
               && a64::is_call(text[i + 1])
         })
         .map(|i| i + 1)
         .collect();
      colors.sort_unstable();
      colors.dedup();
      let [color_site] = colors[..] else {
         continue;
      };
      if a64::x17_free(text, id_site) && a64::x17_free(text, color_site) {
         found.push(Plain {
            id_site: image.addr(id_site),
            id_ptr,
            id_len,
            color_site: image.addr(color_site),
         });
      }
   }
   match found.len() {
      1 => Ok(found.remove(0)),
      0 => Err("the member list's plain role headers aren't in this Discord build".to_owned()),
      n => {
         Err(format!(
            "{n} places look like the member list's plain role headers"
         ))
      },
   }
}

static PLAIN: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();

thread_local! {
   /// The group id of the plain header being built on this thread.
   static PLAIN_ID: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
}

pub fn install_plain(found: &Plain) {
   let _ = PLAIN.set((found.id_ptr, found.id_len));
}

/// At the group id's spill: note it.
pub fn on_plain_id(ctx: &mut Context) {
   if let Some(&(ptr, len)) = PLAIN.get() {
      PLAIN_ID.set(Some((
         ctx.x[ptr as usize] as usize,
         ctx.x[len as usize] as usize,
      )));
   }
}

/// At the label's color: the role's, for a role's header.
pub fn on_plain_color(ctx: &mut Context) {
   let Some((ptr, len)) = PLAIN_ID.take() else {
      return;
   };
   if ptr == 0 || !(1..=20).contains(&len) {
      return;
   }
   // SAFETY: the row's group id `String`, which the builder still holds.
   let id = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
   if let Some(role) = colors::parse_id(id)
      && let Some(rgb) = colors::role(role)
   {
      ctx.x[1] = colors::rgba(rgb, ctx.x[1]);
   }
}

/// Where `b`, `b.cond`, `cbz` or `cbnz` at `at` goes.
fn branch_target(text: &[u32], at: usize) -> Option<usize> {
   let word = text[at];
   let imm19 = |w: u32| {
      let imm = ((w >> 5) & 0x7_FFFF) as i64;
      if imm & (1 << 18) != 0 {
         imm - (1 << 19)
      } else {
         imm
      }
   };
   let offset = if word & 0xFF00_0010 == 0x5400_0000 || word & 0x7E00_0000 == 0x3400_0000 {
      imm19(word)
   } else if let Some((false, to)) = a64::branch(text, at) {
      return Some(to);
   } else {
      return None;
   };
   usize::try_from(at as i64 + offset)
      .ok()
      .filter(|&to| to < text.len())
}

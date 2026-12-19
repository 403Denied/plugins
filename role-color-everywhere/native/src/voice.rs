//! Role colors on the names of people in voice channels, in the channel list.
//!
//! The voice user row's builder takes the channel's server as an
//! `Option<GuildId>` in `x1`/`x2` and spills both at once (`stp x1, x2, [sp,
//! #o]`). Before it builds `voice-user-name-box`, whose id it formats with the
//! user's id (loaded from the stack right before), it loads the name's
//! color from the theme and spills it, as the member list does:
//!
//! ```text
//! ldr  w8, [x8, #0x6a0]       ; the theme's color for voice names
//! str  w8, [sp, #0x63c]       ; <- hooked: w8 becomes the member's color
//! ...
//! ldr  x8, [sp, #0x58]        ; the user's id
//! adrp x9, "voice-user-name-box"@PAGE
//! ```

use std::sync::OnceLock;

use crate::{
   a64,
   code::Code,
   colors,
   member_list::color_spill,
   stub::Context,
};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Found {
   /// The spill of the name's color.
   pub site:      usize,
   pub color_reg: u32,
   /// Where the builder keeps, from its `sp`, the server's `Option` (tag, then
   /// id) and the user.
   pub guild:     usize,
   pub user:      usize,
   /// Where the name, when drawn, applies its color: `when(speaking, |name|
   /// name.color(c))`, the call taking the flag in `w1` and the color's address
   /// in `x2`.
   pub paint:     usize,
}

const NAME: &[u8] = b"voice-user-name-box";
const REACH: usize = 32;

/// How far past the spill the row hands the color to the name's builder.
const BUILDER_REACH: usize = 160;
/// How far into the builder it names the name's paint closure.
const CLOSURE_REACH: usize = 96;
/// How far after loading the color a method passes it on.
const PASS_REACH: usize = 16;
/// Which of the closure's vtable entries may paint it.
const PAINT_ENTRIES: std::ops::Range<usize> = 3..6;

/// The name keeps the spilled color in a closure (its paint), which applies it
/// only while the user speaks. From the spill: the row reloads the color and
/// calls the name's builder; the builder names the closure's vtable; one of its
/// methods loads the color from the closure onto its stack, or passes it to a
/// function that does, and passes that slot's address, with the flag, to the
/// call returned here.
fn paint_site(image: &Code<'_>, site: usize) -> Result<usize, String> {
   let text = &image.text[..];
   let (_, _, spill) = a64::str_w(text[site]).ok_or("no spill")?;
   let reload = (site + 1..(site + BUILDER_REACH).min(text.len()))
      .find(|&i| matches!(a64::ldr_w(text[i]), Some((_, a64::SP, off)) if off == spill))
      .ok_or("the row doesn't pass the name its color")?;
   let call = (reload + 1..(reload + BUILDER_REACH).min(text.len()))
      .find(|&i| a64::is_call(text[i]))
      .ok_or("no name builder")?;
   let builder = a64::callee(text, call).ok_or("no name builder")?;
   let mut sites = Vec::new();
   for i in builder..(builder + CLOSURE_REACH).min(text.len()) {
      let Some((reg, page)) = a64::adrp(text[i]) else {
         continue;
      };
      let Some((_, _, low)) = text
         .get(i + 1)
         .and_then(|&word| a64::add_imm(word))
         .filter(|&(rd, rn, _)| rd == reg && rn == reg)
      else {
         continue;
      };
      let vtable = ((image.addr(i) & !0xFFF) as i64 + page) as usize + low as usize;
      for entry in PAINT_ENTRIES {
         let Some(method) = image.pointer_at(vtable + entry * 8) else {
            continue;
         };
         let Some(at) = image.index_of(method) else {
            continue;
         };
         let Some((start, end)) = image.function_of(at) else {
            continue;
         };
         sites.extend(passes_loaded_color(text, start, end));
         sites.extend(passes_passed_color(image, start, end));
      }
   }
   sites.sort_unstable();
   sites.dedup();
   match sites[..] {
      [paint] if a64::x17_free(text, paint) => Ok(paint),
      [_] => Err("the name's paint uses x17".to_owned()),
      _ => Err(format!("{} places look like the name's paint", sites.len())),
   }
}

/// Calls in `start..end` given `x2 = sp + S` and `w1` a flag, where `S` holds a
/// color the function loaded from its closure, its first argument (`ldr wC,
/// [xSelf, #o]; str wC, [sp, #S]`).
fn passes_loaded_color(text: &[u32], start: usize, end: usize) -> Vec<usize> {
   let mut found = Vec::new();
   let Some(closure) = (start..(start + 24).min(end)).find_map(|i| {
      a64::mov_x(text[i])
         .filter(|&(_, from)| from == 0)
         .map(|(to, _)| to)
   }) else {
      return found;
   };
   for i in start..end.saturating_sub(1) {
      let (Some((loaded, base, _)), Some((stored, a64::SP, slot))) =
         (a64::ldr_w(text[i]), a64::str_w(text[i + 1]))
      else {
         continue;
      };
      if loaded != stored || base != closure {
         continue;
      }
      for j in i + 2..end.saturating_sub(2) {
         if matches!(a64::add_imm(text[j]), Some((2, a64::SP, imm)) if imm == u64::from(slot))
            && matches!(a64::mov_x(text[j + 1]), Some((1, _)))
            && a64::is_call(text[j + 2])
         {
            found.push(j + 2);
         }
      }
   }
   found
}

/// Calls given `x2 = sp + S` and `w1` a flag in a function that a call in
/// `start..end` passes a color loaded from memory (`ldr wC, [xN, #o]`) to, the
/// function spilling it to `S` at once (`str wC, [sp, #S]`).
fn passes_passed_color(image: &Code<'_>, start: usize, end: usize) -> Vec<usize> {
   let text = &image.text[..];
   let mut found = Vec::new();
   for i in start..end {
      let Some((color, base, _)) = a64::ldr_w(text[i]) else {
         continue;
      };
      if base == a64::SP {
         continue;
      }
      for call in (i + 1..(i + PASS_REACH).min(end)).filter(|&j| a64::is_call(text[j])) {
         let Some(callee) = a64::callee(text, call) else {
            continue;
         };
         let Some((_, callee_end)) = image.function_of(callee) else {
            continue;
         };
         let Some(slot) = (callee..(callee + 24).min(callee_end)).find_map(|j| {
            a64::str_w(text[j])
               .filter(|&(stored, base, _)| stored == color && base == a64::SP)
               .map(|(.., slot)| slot)
         }) else {
            continue;
         };
         for j in callee..callee_end.saturating_sub(2) {
            if matches!(a64::add_imm(text[j]), Some((2, a64::SP, imm)) if imm == u64::from(slot))
               && matches!(a64::mov_x(text[j + 1]), Some((1, _)))
               && a64::is_call(text[j + 2])
            {
               found.push(j + 2);
            }
         }
      }
   }
   found
}

pub fn locate(image: &Code<'_>) -> Result<Found, String> {
   let text = &image.text[..];
   let mut found = Vec::new();
   for at in image.refs_to(&image.find_bytes(NAME)) {
      // `add` follows the `adrp`; the user's id is loaded just before it.
      let adrp = at - 1;
      let Some((_, a64::SP, user)) = text
         .get(adrp.wrapping_sub(1))
         .and_then(|&word| a64::ldr_x(word))
      else {
         continue;
      };
      let Some(site) = color_spill(text, adrp, REACH) else {
         continue;
      };
      let Some((start, _)) = image.function_of(site) else {
         continue;
      };
      let Some((color_reg, ..)) = a64::str_w(text[site]) else {
         continue;
      };
      // Past the frame's `sub sp`, the arguments' spill.
      let guild = text[start..(start + 32).min(site)]
         .iter()
         .find_map(|&word| {
            match a64::stp_x(word) {
               Some((1, 2, a64::SP, offset)) => usize::try_from(offset).ok(),
               _ => None,
            }
         });
      let Some(guild) = guild else {
         continue;
      };
      if !a64::x17_free(text, site) {
         continue;
      }
      let Ok(paint) = paint_site(image, site) else {
         continue;
      };
      found.push(Found {
         site: image.addr(site),
         color_reg,
         guild,
         user: user as usize,
         paint: image.addr(paint),
      });
   }
   match found.len() {
      1 => Ok(found.remove(0)),
      0 => Err("voice user names aren't in this Discord build".to_owned()),
      n => Err(format!("{n} places look like voice user names")),
   }
}

static LAYOUT: OnceLock<(u32, usize, usize)> = OnceLock::new();

pub fn install(found: &Found) {
   let _ = LAYOUT.set((found.color_reg, found.guild, found.user));
}

/// At the name's color: the member's top role color, in a server.
pub fn on_color(ctx: &mut Context) {
   let Some(&(color_reg, guild, user)) = LAYOUT.get() else {
      return;
   };
   let sp = ctx.sp();
   // SAFETY: the builder's own spills, in its frame, which this site always has
   // written.
   let (tag, guild, user) = unsafe {
      (
         *((sp + guild) as *const u32),
         *((sp + guild + 8) as *const u64),
         *((sp + user) as *const u64),
      )
   };
   if tag & 1 == 0 || guild == 0 || user == 0 {
      return;
   }
   if let Some(rgb) = colors::member(guild, user)
      && let Some(reg) = ctx.x.get_mut(color_reg as usize)
   {
      // Marked as the plugin's (alpha one short of opaque), for `on_paint`.
      *reg = colors::rgba(rgb, *reg) & !0xFF | MARK;
   }
}

/// The alpha the plugin gives the colors it swaps in, which looks the same as
/// opaque.
const MARK: u64 = 0xFE;

/// At the name's paint: the plugin's colors apply whether or not the user
/// speaks.
pub fn on_paint(ctx: &mut Context) {
   let color = ctx.x[2] as *const u32;
   if color.is_null() {
      return;
   }
   // SAFETY: the paint passes the address of the color slot on its stack.
   if u64::from(unsafe { *color } & 0xFF) == MARK {
      ctx.x[1] = 1;
   }
}

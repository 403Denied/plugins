//! Finds the code [`crate::icons`] hooks and calls, by the strings it uses and
//! the shape of the instructions around them. Anything not found exactly once
//! is an error, and nothing is hooked.

use crate::{
   a64::{
      SP,
      add_imm,
      branch,
      callee,
      is_sub_sp,
      ldr_w,
      ldr_x,
      mov_x,
      x17_free,
   },
   code::Code,
};

/// What the icons need, as addresses in the running image and offsets in the
/// mention's frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Found {
   /// Pushes an inline box (`x1`) into a text element (`x0`), the element
   /// coming back in `x8`.
   pub push:            usize,
   /// Where the role mention's dot push returns to.
   pub dot_return:      usize,
   /// Where the dot code and the code that skips it meet.
   pub join:            usize,
   /// Where the mention's text element is in its frame at `join`.
   pub element:         usize,
   /// Where the mention's frame says whether the dot was drawn (`1`).
   pub dot_drawn:       usize,
   /// Where the mention's frame keeps the context whose CDN settings are at
   /// `0x40`.
   pub context_slot:    usize,
   /// Clones the CDN settings.
   pub clone_cdn:       usize,
   /// A channel mention's server icon image.
   pub server_icon:     usize,
   /// The URL of a server's icon.
   pub server_icon_url: usize,
   /// The URL of a role's icon.
   pub role_icon_url:   usize,
   /// A unicode emoji's image.
   pub emoji_image:     usize,
}

/// `fmul s0, s8, s0`.
const FMUL_S0_S8_S0: u32 = 0x1E20_0900;
/// `cmp w8, #1`.
const CMP_W8_1: u32 = 0x7100_051F;
/// `mov w5, #0`.
const MOV_W5_0: u32 = 0x5280_0005;
/// `mov w9, #0x98`, the size of an inline box.
const MOV_W9_BOX: u32 = 0x5280_1309;
/// `mov w2, #0xa8`, the size of a text element.
const MOV_W2_ELEMENT: u32 = 0x5280_1502;

pub fn locate(image: &Code<'_>) -> Result<Found, String> {
   let text = &image.text[..];
   let dot_ref = only(
      string_refs(image, b"role-mention-dot"),
      "the role mention dot's id",
   )?;
   let (start, end) = image
      .function_of(dot_ref)
      .ok_or("no function around the dot")?;

   // The push: a call just after the dot's id, to a function that sizes boxes
   // at 0x98 bytes.
   let dot_call = (dot_ref + 1..(dot_ref + 10).min(end))
      .find(|&at| callee(text, at).is_some_and(|to| body(image, to).contains(&MOV_W9_BOX)))
      .ok_or("no push after the dot")?;
   let push = callee(text, dot_call).ok_or("no push")?;

   // The join: two past the push, where a `b.ne` after `ldr w8, [sp, #drawn];
   // cmp w8, #1` lands.
   let join = dot_call + 2;
   let skips = (start..end)
      .filter(|&at| conditional(text[at]).is_some_and(|off| at as i64 + off == join as i64))
      .filter_map(|at| {
         (text[at - 1] == CMP_W8_1)
            .then(|| ldr_w(text[at - 2]))
            .flatten()
      })
      .filter(|&(t, n, _)| t == 8 && n == SP)
      .map(|(_, _, off)| off as usize)
      .collect::<Vec<_>>();
   let dot_drawn = only(skips, "the dot's skip")?;

   // At the join, a copy of the element (0xa8 bytes) from `sp + element`.
   let copy = callee(text, join).ok_or("no copy at the join")?;
   let element = copy_source(text, copy).ok_or("the join's copy isn't one")?;

   // The mention's pill: a call after its id whose thunk loads `x4` from the
   // frame and jumps.
   let pill_ref = only(
      string_refs(image, b"mention-pill")
         .into_iter()
         .filter(|&at| (start..end).contains(&at))
         .collect(),
      "the mention pill's id",
   )?;
   let (context_slot, pill) = (pill_ref + 1..(pill_ref + 20).min(end))
      .filter_map(|at| branch(text, at).filter(|&(link, _)| link).map(|(_, to)| to))
      .find_map(|to| context_thunk(text, to))
      .ok_or("no pill call")?;

   // In the pill: the server icon's URL thunk (`mov w5, #0; b url`), then the
   // CDN clone (`x0` at `0x40` in the context), then the icon (`x1` the server
   // id).
   let (pill_start, pill_end) = image.function_of(pill).ok_or("no pill function")?;
   let url_calls = (pill_start..pill_end)
      .filter(|&at| {
         branch(text, at).is_some_and(|(link, to)| link && text.get(to) == Some(&MOV_W5_0))
      })
      .collect::<Vec<_>>();
   let url_call = only(url_calls, "the server icon URL call")?;
   let server_icon_url = callee(text, url_call)
      .and_then(|thunk| branch(text, thunk + 1))
      .map(|(_, to)| to)
      .ok_or("no URL builder")?;
   let clone_call = (url_call + 1..(url_call + 20).min(pill_end))
      .find(|&at| {
         branch(text, at).is_some_and(|(link, _)| link)
            && add_imm(text[at - 1]).is_some_and(|(d, _, imm)| d == 0 && imm == 0x40)
      })
      .ok_or("no CDN clone")?;
   let icon_call = (clone_call + 1..(clone_call + 20).min(pill_end))
      .find(|&at| {
         branch(text, at).is_some_and(|(link, _)| link)
            && mov_x(text[at - 1]).is_some_and(|(d, _)| d == 1)
      })
      .ok_or("no server icon")?;

   // The role icon's URL: the function using its URL template.
   let role_ref = only(
      string_refs(image, b"\xC0\x0C/role-icons/"),
      "the role icon URL template",
   )?;
   let (role_icon_url, _) = image
      .function_of(role_ref)
      .ok_or("no role icon URL function")?;

   // A unicode emoji's image: in the member list's role icon, after `fmul s0,
   // s8, s0; add x8, sp, #8` and one call, the next call.
   let header_ref = only(
      string_refs(image, b"member-group-role-icon-image"),
      "the member list role icon's id",
   )?;
   let (header_start, header_end) = image
      .function_of(header_ref)
      .ok_or("no member list role icon")?;
   let emoji_calls = (header_start..header_end)
      .filter_map(|at| branch(text, at).filter(|&(link, _)| link).map(|(_, to)| to))
      .filter_map(|to| emoji_call(image, to))
      .collect::<std::collections::BTreeSet<_>>();
   let emoji_image = only(emoji_calls.into_iter().collect(), "the emoji image call")?;

   for (what, at) in [
      ("the push", push),
      ("the join", join),
      ("the server icon URL", server_icon_url),
   ] {
      hookable(image, at).map_err(|err| format!("{what}: {err}"))?;
   }
   for (what, at) in [
      ("the CDN clone", clone_call),
      ("the server icon", icon_call),
   ] {
      callee(text, at).ok_or(format!("{what}: no callee"))?;
   }
   if !is_sub_sp(text[role_icon_url]) || !is_sub_sp(text[emoji_image]) {
      return Err("the URL or emoji function doesn't start like one".to_owned());
   }
   let at = |index: usize| image.addr(index);
   Ok(Found {
      push: at(push),
      dot_return: at(dot_call + 1),
      join: at(join),
      element,
      dot_drawn,
      context_slot,
      clone_cdn: at(callee(text, clone_call).unwrap_or_default()),
      server_icon: at(callee(text, icon_call).unwrap_or_default()),
      server_icon_url: at(server_icon_url),
      role_icon_url: at(role_icon_url),
      emoji_image: at(emoji_image),
   })
}

fn only(found: Vec<usize>, what: &str) -> Result<usize, String> {
   match found[..] {
      [one] => Ok(one),
      [] => Err(format!("{what}: not found")),
      _ => Err(format!("{what}: found {} times", found.len())),
   }
}

/// The `add`s that make the address of `needle` in `__TEXT`'s constants.
fn string_refs(image: &Code<'_>, needle: &[u8]) -> Vec<usize> {
   image.refs_to(&image.find_bytes(needle))
}

/// The instructions of the function starting at `at`.
fn body<'c>(image: &'c Code<'_>, at: usize) -> &'c [u32] {
   image
      .function_of(at)
      .map_or(&[], |(start, end)| &image.text[start..end])
}

/// A conditional branch's offset in instructions: `b.cond`, `cbz`/`cbnz`,
/// `tbz`/`tbnz`.
fn conditional(word: u32) -> Option<i64> {
   let signed = |value: u32, bits: u32| {
      let value = i64::from(value);
      if value & (1 << (bits - 1)) != 0 {
         value - (1 << bits)
      } else {
         value
      }
   };
   if word & 0xFF00_0010 == 0x5400_0000 || word & 0x7E00_0000 == 0x3400_0000 {
      Some(signed((word >> 5) & 0x7_FFFF, 19))
   } else if word & 0x7E00_0000 == 0x3600_0000 {
      Some(signed((word >> 5) & 0x3FFF, 14))
   } else {
      None
   }
}

/// Where a copy helper (`x0`, `x1` made from `sp`, `mov w2, #0xa8`, `b memcpy`)
/// copies from.
fn copy_source(text: &[u32], at: usize) -> Option<usize> {
   let words = text.get(at..at + 6)?;
   let mut source = 0u64;
   let mut from_sp = false;
   for &word in &words[..4] {
      let (d, n, imm) = add_imm(word)?;
      if d == 1 {
         from_sp |= n == SP;
         source += imm;
      }
   }
   (from_sp && words[4] == MOV_W2_ELEMENT && branch(text, at + 5).is_some_and(|(link, _)| !link))
      .then_some(source as usize)
}

/// A thunk that loads `x4` from the frame and jumps: `(the frame offset, where
/// it jumps)`.
fn context_thunk(text: &[u32], at: usize) -> Option<(usize, usize)> {
   let words = text.get(at..at + 8)?;
   let slot = words
      .iter()
      .find_map(|&word| ldr_x(word).filter(|&(t, n, _)| t == 4 && n == SP))?
      .2;
   let jump = (at..at + 8).find_map(|i| branch(text, i).filter(|&(link, _)| !link))?;
   Some((slot as usize, jump.1))
}

/// In the function at `at`: `fmul s0, s8, s0; add x8, sp, #8; bl _; bl emoji`.
fn emoji_call(image: &Code<'_>, at: usize) -> Option<usize> {
   let text = &image.text[..];
   let (start, end) = image.function_of(at)?;
   if start != at {
      return None;
   }
   (start..end.saturating_sub(3)).find_map(|i| {
      (text[i] == FMUL_S0_S8_S0
         && add_imm(text[i + 1]) == Some((8, SP, 8))
         && branch(text, i + 2).is_some_and(|(link, _)| link))
      .then(|| callee(text, i + 3))
      .flatten()
   })
}

/// Whether a hook can go at `at`: `x17` free there, and nothing in its function
/// branching into the three instructions after it, which the hook overwrites.
fn hookable(image: &Code<'_>, at: usize) -> Result<(), String> {
   let text = &image.text[..];
   if !x17_free(text, at) {
      return Err("x17 is in use".to_owned());
   }
   let (start, end) = image.function_of(at).ok_or("no function")?;
   for i in start..end {
      let to = conditional(text[i])
         .map(|off| i as i64 + off)
         .or_else(|| branch(text, i).map(|(_, to)| to as i64));
      if to.is_some_and(|to| (at as i64 + 1..=at as i64 + 3).contains(&to)) {
         return Err(format!(
            "a branch lands at {:#x}",
            image.offset(image.addr(to.unwrap_or_default() as usize))
         ));
      }
   }
   Ok(())
}

/// The locator on a Discord executable from disk, as Sunbird's `sigscan
/// check` runs its own on each new build:
/// `DISCORD_EXE=<path> cargo test --release -- --ignored`.
#[cfg(test)]
mod check {
   use phoenix_sigs::index::{
      Index,
      Isa,
   };

   use super::*;

   #[test]
   #[ignore = "needs a Discord executable in DISCORD_EXE"]
   fn locates_on_discord() {
      let path = std::env::var("DISCORD_EXE").expect("DISCORD_EXE names a Discord executable");
      let data = std::fs::read(&path).expect("reading DISCORD_EXE");
      let file = phoenix_sigs::file::BinaryFile::parse(&path, &data).expect("parsing DISCORD_EXE");
      let index = Index::new(file.image(), Isa::HOST);
      let code = Code::new(&index, file.image()).expect("Discord's code");
      let found = locate(&code).expect("found once");
      eprintln!("{found:x?}");
   }
}

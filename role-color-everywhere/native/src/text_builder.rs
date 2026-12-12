//! Role colors on names in the reactors list and in poll results.
//!
//! Both draw the name with Phoenix's shared text builder (`text(variant, tone,
//! text, theme)`), which picks the text's color from the theme by `tone`
//! through a jump table and hands it on:
//!
//! ```text
//! ldr  w19, [x20, #0xaa8]   ; one case per tone, each then `b` to:
//! mov  x1, x19              ; <- hooked: w19 becomes the person's color
//! bl   ...                  ; set the text color
//! ```
//!
//! The hook knows who is asking by the return address the builder saved, and
//! reads the user's id from the caller: the reactors list keeps it in a slot of
//! its frame, poll results keep a pointer to it, plus an offset, in a
//! callee-saved register the builder saved too.
//!
//! Neither list says which server it is in, so the user is asked for with a
//! server id no server has (0 for reactors, 1 for voters), which the plugin
//! answers from the reactions or votes Discord sent it.

use std::{
   collections::HashMap,
   sync::OnceLock,
};

use crate::{
   a64,
   code::Code,
   colors,
   stub::Context,
};

/// Where a caller keeps the user's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Source {
   /// At `fp - offset`, in the caller's frame.
   Frame(usize),
   /// At `reg + offset`, `reg` being one the builder saves.
   Reg(u32, usize),
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Caller {
   /// The address after its call to the builder.
   pub ret:    usize,
   pub source: Source,
   /// The server id the user is asked for with.
   pub server: u64,
}

/// The servers the reactors list and poll results ask for people with.
pub const REACTORS: u64 = 0;
pub const VOTERS: u64 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Found {
   pub site:      usize,
   pub color_reg: u32,
   /// The builder's saves of callee-saved registers, by register: their offsets
   /// from its `sp`.
   pub saves:     HashMap<u32, usize>,
   pub reactors:  Result<Caller, String>,
   pub voters:    Result<Caller, String>,
}

/// The builder's color site in function `start`: a `mov x1, xR` that at least
/// five `ldr wR, [xB, #o]` reach, each by `b` or falling through. Returns
/// `(site, R)`.
fn color_site(text: &[u32], start: usize, end: usize) -> Option<(usize, u32)> {
   let mut sites = HashMap::<usize, (u32, usize)>::new();
   for i in start..end.saturating_sub(1) {
      let Some((reg, base, _)) = a64::ldr_w(text[i]) else {
         continue;
      };
      if base == a64::SP {
         continue;
      }
      let to = match a64::branch(text, i + 1) {
         Some((false, to)) => to,
         _ => i + 1,
      };
      if (start..end).contains(&to) && a64::mov_x(text[to]) == Some((1, reg)) {
         sites.entry(to).or_insert((reg, 0)).1 += 1;
      }
   }
   let sites: Vec<_> = sites.into_iter().filter(|&(_, (_, n))| n >= 5).collect();
   (sites.len() == 1).then(|| (sites[0].0, sites[0].1.0))
}

/// The builder's frame: `sub sp, sp, #n` first, then its saves.
fn saves(text: &[u32], start: usize) -> Option<HashMap<u32, usize>> {
   a64::is_sub_sp(text[start]).then_some(())?;
   let mut saves = HashMap::new();
   for &word in &text[start + 1..start + 12] {
      if let Some((a, b, a64::SP, offset)) = a64::stp_x(word) {
         let offset = usize::try_from(offset).ok()?;
         saves.insert(a, offset);
         saves.insert(b, offset + 8);
      }
   }
   (saves.contains_key(&29) && saves.contains_key(&30)).then_some(saves)
}

/// The builder, found from the reactors list's call to it, just before
/// `reactor-name`.
fn builder(image: &Code<'_>, label: usize) -> Option<(usize, usize)> {
   (label.saturating_sub(6)..label).rev().find_map(|i| {
      let callee = a64::callee(&image.text, i)?;
      let (start, end) = image.function_of(callee)?;
      (start == callee && color_site(&image.text, start, end).is_some()).then_some((i, callee))
   })
}

fn reactors(image: &Code<'_>, call: usize) -> Result<Caller, String> {
   let text = &image.text[..];
   let (start, _) = image.function_of(call).ok_or("no function")?;
   // `stur xU, [x29, #-o]` of a callee-saved register last loaded with `ldr xU,
   // [xP]`. The function may keep it in more than one slot; the first is taken.
   let mut slots: Vec<_> = (start..call)
      .filter_map(|i| {
         let (reg, 29, offset) = a64::stur_x(text[i])? else {
            return None;
         };
         let offset = usize::try_from(-offset).ok()?;
         let load = a64::last_write(text, start, i, reg)?;
         ((19..=28).contains(&reg) && matches!(a64::ldr_x(text[load]), Some((_, base, 0)) if base != a64::SP && base != reg))
            .then_some((load, offset))
      })
      .collect();
   slots.dedup_by_key(|&mut (load, _)| load);
   match slots[..] {
      [(_, offset)] => {
         Ok(Caller {
            ret:    image.addr(call + 1),
            source: Source::Frame(offset),
            server: REACTORS,
         })
      },
      _ => {
         Err(format!(
            "{} places in the reactors list look like the user's id",
            slots.len()
         ))
      },
   }
}

fn voters(image: &Code<'_>, builder: usize, saves: &HashMap<u32, usize>) -> Result<Caller, String> {
   let text = &image.text[..];
   let mut found = Vec::new();
   for piece in image.refs_to(&image.find_bytes(b"\x0dvoter-avatar-")) {
      let Some((start, end)) = image.function_of(piece) else {
         continue;
      };
      // The id's argument: `stp xP, xFormat, [sp, #a]` just before, `xP` from
      // `add xP, xB, #k`.
      let Some(pointer) = text[piece.saturating_sub(5)..piece]
         .iter()
         .find_map(|&word| {
            a64::stp_x(word)
               .filter(|&(_, _, base, _)| base == a64::SP)
               .map(|(p, ..)| p)
         })
      else {
         continue;
      };
      let Some(made) = a64::last_write(text, start, piece, pointer) else {
         continue;
      };
      let Some((_, base, offset)) = a64::add_imm(text[made]) else {
         continue;
      };
      if !(19..=28).contains(&base) || !saves.contains_key(&base) {
         continue;
      }
      let Some(call) = (piece..end).find(|&i| a64::callee(text, i) == Some(builder)) else {
         continue;
      };
      if a64::last_write(text, made, call, base).is_some() {
         continue;
      }
      found.push(Caller {
         ret:    image.addr(call + 1),
         source: Source::Reg(base, offset as usize),
         server: VOTERS,
      });
   }
   match found[..] {
      [caller] => Ok(caller),
      _ => {
         Err(format!(
            "{} places look like poll results' voter names",
            found.len()
         ))
      },
   }
}

pub fn locate(image: &Code<'_>) -> Result<Found, String> {
   let labels = image.refs_to(&image.find_bytes(b"reactor-name"));
   let found: Vec<_> = labels
      .iter()
      .filter_map(|&label| builder(image, label))
      .collect();
   let &[(call, builder)] = &found[..] else {
      return Err(format!(
         "{} places look like the reactors list's names",
         found.len()
      ));
   };
   let text = &image.text[..];
   let (start, end) = image.function_of(builder).ok_or("no builder")?;
   let (site, color_reg) = color_site(text, start, end).ok_or("no color in the text builder")?;
   let saves = saves(text, start).ok_or("the text builder's frame isn't as expected")?;
   if !a64::x17_free(text, site) {
      return Err("the text builder's color site needs x17".to_owned());
   }
   let reactors = reactors(image, call);
   let voters = voters(image, builder, &saves);
   Ok(Found {
      site: image.addr(site),
      color_reg,
      saves,
      reactors,
      voters,
   })
}

struct Layout {
   color_reg: u32,
   fp:        usize,
   lr:        usize,
   saves:     HashMap<u32, usize>,
   callers:   Vec<Caller>,
}

static LAYOUT: OnceLock<Layout> = OnceLock::new();

pub fn install(found: &Found, callers: Vec<Caller>) {
   let _ = LAYOUT.set(Layout {
      color_reg: found.color_reg,
      fp: found.saves[&29],
      lr: found.saves[&30],
      saves: found.saves.clone(),
      callers,
   });
}

/// At the text's color: the person's, for a caller that draws a person's name.
pub fn on_color(ctx: &mut Context) {
   let Some(layout) = LAYOUT.get() else {
      return;
   };
   let sp = ctx.sp();
   // SAFETY: the builder's saves, in its frame.
   let lr = unsafe { *((sp + layout.lr) as *const usize) };
   let Some(caller) = layout.callers.iter().find(|caller| caller.ret == lr) else {
      return;
   };
   // SAFETY: where that caller keeps the user's id when it calls the builder
   // (see `locate`).
   let user = unsafe {
      match caller.source {
         Source::Frame(offset) => {
            let fp = *((sp + layout.fp) as *const usize);
            *((fp - offset) as *const u64)
         },
         Source::Reg(reg, offset) => {
            let Some(&save) = layout.saves.get(&reg) else {
               return;
            };
            let base = *((sp + save) as *const usize);
            *((base + offset) as *const u64)
         },
      }
   };
   if user == 0 {
      return;
   }
   if let Some(rgb) = colors::member(caller.server, user)
      && let Some(reg) = ctx.x.get_mut(layout.color_reg as usize)
   {
      *reg = colors::rgba(rgb, *reg);
   }
}

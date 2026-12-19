//! Role gradients, on any text drawn in a gradient role's primary color.
//!
//! Phoenix paints a line of text in `paint_line(window, args)`: `args` holds
//! the shaped line and its decoration runs (a length in bytes and a color
//! each), and for each glyph it looks up the glyph's run and calls
//! `paint_glyph(window, font, glyph, &color)` with the run's color:
//!
//! ```text
//! ldp  x8, x9, [sp, #0x28]    ; the run's color
//! str  x9, [sp, #0x260]       ; <- hooked: the glyph's color becomes its point on the gradient
//! str  x8, [sp, #0x268]
//! add  x3, sp, #0x260         ; &color
//! mov  x0, x23
//! mov  v1.16b, v14.16b        ; in newer builds
//! bl   paint_glyph
//! ```
//!
//! The other hooks give role-colored text its role's primary color. At
//! `paint_line`'s entry this plans, for each glyph of a run in a gradient
//! role's primary color, its color along the run's width; at each glyph it
//! swaps the planned color into the two registers about to be stored
//! as the color. (`ShadowHook` may overwrite 16 bytes from the hooked
//! instruction, which must not hold another branch's target: the `mov` after
//! them is one.) Discord draws its own gradient names another way, so they are
//! left as they are.

use std::{
   cell::RefCell,
   sync::atomic::{
      AtomicU32,
      Ordering,
   },
};

use crate::{
   a64,
   code::Code,
   colors,
   stub::Context,
};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Found {
   /// `paint_line`'s first instruction.
   pub line:  usize,
   /// The first store of the glyph's color before its call to `paint_glyph`.
   pub glyph: usize,
   /// The registers holding the color's low and high halves there.
   pub low:   u32,
   pub high:  u32,
}

/// For `status`: lines seen, lines planned, glyphs recolored, planned glyphs
/// passed by.
pub static STATS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

pub fn stats() -> String {
   let [lines, planned, swapped, missed] =
      STATS.each_ref().map(|count| count.load(Ordering::Relaxed));
   format!(
      "gradients {}: lines {lines}, planned {planned}, glyphs {swapped}, missed {missed}",
      colors::gradient_count()
   )
}

static LOW: AtomicU32 = AtomicU32::new(u32::MAX);
static HIGH: AtomicU32 = AtomicU32::new(u32::MAX);

pub fn install(found: &Found) {
   LOW.store(found.low, Ordering::Relaxed);
   HIGH.store(found.high, Ordering::Relaxed);
}

/// `paint_line`'s arguments: the shaped line, then the decoration runs' pointer
/// and length.
const ARGS_LAYOUT: usize = 0x8;
const ARGS_RUNS: usize = 0x10;
const ARGS_RUN_COUNT: usize = 0x18;
/// A decoration run: its length in bytes, then its color.
const RUN_SIZE: usize = 0x5C;
const RUN_LEN: usize = 0x48;
const RUN_COLOR: usize = 0x4C;
/// The shaped line: its shaped runs' pointer and length, and its width.
const LAYOUT_RUNS: usize = 0x8;
const LAYOUT_RUN_COUNT: usize = 0x10;
const LAYOUT_WIDTH: usize = 0x24;
/// A shaped run (one font): its glyphs' pointer and length.
const SHAPED_SIZE: usize = 0x20;
const SHAPED_GLYPHS: usize = 0x8;
const SHAPED_GLYPH_COUNT: usize = 0x10;
/// A glyph: its position (`x` first), its byte index in the text, its id.
const GLYPH_SIZE: usize = 0x18;
const GLYPH_INDEX: usize = 0x8;
const GLYPH_ID: usize = 0x10;

/// More than any line holds; past it, the line is left alone.
const MAX_RUNS: usize = 4096;
const MAX_GLYPHS: usize = 1 << 16;

/// `str xT, [xN, #off]` (64-bit, unsigned offset): `(T, N, off)`.
fn str_x(word: u32) -> Option<(u32, u32, u32)> {
   (word & 0xFFC0_0000 == 0xF900_0000).then_some((
      word & 31,
      (word >> 5) & 31,
      ((word >> 10) & 0xFFF) * 8,
   ))
}

/// A conditional branch's offset in instructions: `b.cond`, `cbz`/`cbnz`,
/// `tbz`/`tbnz`.
fn conditional(word: u32) -> Option<isize> {
   let signed = |value: u32, bits: u32| ((value << (32 - bits)) as i32 >> (32 - bits)) as isize;
   if word & 0xFF00_0010 == 0x5400_0000 || word & 0x7E00_0000 == 0x3400_0000 {
      return Some(signed((word >> 5) & 0x7_FFFF, 19));
   }
   (word & 0x7E00_0000 == 0x3600_0000).then(|| signed((word >> 5) & 0x3FFF, 14))
}

/// `mov wD, #imm` (`movz`, no shift).
fn movz_w(word: u32) -> Option<(u32, u32)> {
   (word & 0xFFE0_0000 == 0x5280_0000).then_some((word & 31, (word >> 5) & 0xFFFF))
}

/// `mov vD.16b, vN.16b`.
fn mov_v(word: u32) -> bool {
   word & 0xFFE0_FC00 == 0x4EA0_1C00 && (word >> 16) & 31 == (word >> 5) & 31
}

/// If `text[at]` is the `bl paint_glyph` of the sequence above, where its
/// color's first store is.
fn glyph_call(text: &[u32], at: usize) -> Option<usize> {
   if !matches!(a64::branch(text, at), Some((true, _))) {
      return None;
   }
   let mov = at.checked_sub(1)?;
   let mov = if mov_v(text[mov]) {
      mov.checked_sub(1)?
   } else {
      mov
   };
   let site = mov.checked_sub(3)?;
   let Some((0, _)) = a64::mov_x(text[mov]) else {
      return None;
   };
   let Some((3, a64::SP, color)) = a64::add_imm(text[mov - 1]) else {
      return None;
   };
   let color = color as u32;
   (site >= 3
      && matches!(str_x(text[mov - 2]), Some((_, a64::SP, off)) if off == color + 8)
      && matches!(str_x(text[site]), Some((_, a64::SP, off)) if off == color)
      && matches!(a64::ldp_x(text[site - 1]), Some((_, _, a64::SP, _)))
      // The emoji's call, which jumps past this one.
      && matches!(a64::branch(text, site - 2), Some((false, past)) if past == at + 1)
      && matches!(a64::branch(text, site - 3), Some((true, _))))
   .then_some(site)
}

/// How far into `paint_line` it reads its arguments: newer builds read the
/// runs after the line's metrics.
const HEAD: usize = 128;

/// Whether `paint_line`, `text[start..end]`, reads its arguments and runs as
/// this expects.
fn reads_as_expected(text: &[u32], start: usize, end: usize) -> bool {
   let head = &text[start..(start + HEAD).min(end)];
   let Some(args) = head.iter().find_map(|&word| {
      a64::mov_x(word)
         .filter(|&(_, from)| from == 1)
         .map(|(to, _)| to)
   }) else {
      return false;
   };
   let loads = |off: i32| {
      head.iter().any(
         |&word| matches!(a64::ldp_x(word), Some((_, _, base, at)) if base == args && at == off),
      )
   };
   let body = &text[start..end];
   loads(0)
      && loads(ARGS_RUNS as i32)
      && body
         .iter()
         .any(|&word| matches!(movz_w(word), Some((_, imm)) if imm as usize == RUN_SIZE))
      && body
         .iter()
         .any(|&word| matches!(a64::ldr_w(word), Some((_, _, off)) if off as usize == RUN_LEN))
}

pub fn locate(image: &Code<'_>) -> Result<Found, String> {
   let text = &image.text[..];
   let calls: Vec<(usize, usize)> = (0..text.len())
      .filter_map(|at| glyph_call(text, at).map(|site| (at, site)))
      .collect();
   let [(call, site)] = calls[..] else {
      return Err(format!("found {} calls to paint a glyph", calls.len()));
   };
   let (start, end) = image
      .function_of(call)
      .ok_or("no function around the glyph's call")?;
   if !reads_as_expected(text, start, end) {
      return Err("the line's painter doesn't read its runs as expected".to_owned());
   }
   if !a64::x17_free(text, site) {
      return Err("x17 is live at the glyph's color".to_owned());
   }
   // What ShadowHook may overwrite must not be jumped into.
   let into = |i: usize| {
      a64::branch(text, i)
         .map(|(_, to)| to)
         .or_else(|| conditional(text[i]).and_then(|off| i.checked_add_signed(off)))
   };
   if (start..end).any(|i| into(i).is_some_and(|to| (site + 1..site + 4).contains(&to))) {
      return Err("a branch lands inside the glyph's color".to_owned());
   }
   let (Some((low, ..)), Some((high, ..))) = (str_x(text[site]), str_x(text[site + 1])) else {
      return Err("no color stores".to_owned());
   };
   Ok(Found {
      line: image.addr(start),
      glyph: image.addr(site),
      low,
      high,
   })
}

/// A glyph's planned color: its id and run color, to know it by, and the
/// gradient's color.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Planned {
   pub id:   u32,
   pub from: [u32; 4],
   pub to:   [f32; 4],
}

#[derive(Default)]
struct Plan {
   glyphs: Vec<Planned>,
   next:   usize,
}

thread_local! {
   static PLAN: RefCell<Plan> = RefCell::default();
}

/// A glyph as the plan reads it: its `x`, byte index and id.
#[derive(Clone, Copy, Debug)]
pub struct Glyph {
   pub x:     f32,
   pub index: usize,
   pub id:    u32,
}

/// The colors of the glyphs in runs whose color starts a gradient (`stops` says
/// which), each by where its middle sits in its stretch of such runs, `width`
/// being the line's.
pub fn plan(
   runs: &[(u32, [f32; 4])],
   glyphs: &[Glyph],
   width: f32,
   stops: impl Fn([f32; 4]) -> Option<Vec<u32>>,
) -> Vec<Planned> {
   let gradients: Vec<Option<Vec<u32>>> = runs.iter().map(|&(_, color)| stops(color)).collect();
   if gradients.iter().all(Option::is_none) {
      return Vec::new();
   }
   // Each glyph's run, as `paint_line` finds it.
   let mut owner = Vec::with_capacity(glyphs.len());
   let (mut run, mut end) = (0, runs.first().map_or(0, |&(len, _)| len as usize));
   for glyph in glyphs {
      while glyph.index >= end && run + 1 < runs.len() {
         run += 1;
         end += runs[run].0 as usize;
      }
      owner.push((glyph.index < end).then_some(run));
   }
   let next_x = |at: usize| glyphs.get(at + 1).map_or(width, |glyph| glyph.x);
   let mut planned = Vec::new();
   let mut at = 0;
   while at < glyphs.len() {
      let Some(Some(stops)) = owner[at].map(|run| &gradients[run]) else {
         at += 1;
         continue;
      };
      let color = runs[owner[at].unwrap_or_default()].1;
      let span_end = (at..glyphs.len())
         .find(|&i| owner[i].is_none_or(|run| runs[run].1 != color || gradients[run].is_none()))
         .unwrap_or(glyphs.len());
      let (left, right) = (glyphs[at].x, next_x(span_end - 1));
      let span = right - left;
      for (i, glyph) in glyphs.iter().enumerate().take(span_end).skip(at) {
         let middle = f32::midpoint(glyph.x, next_x(i));
         let t = if span > 0.0 {
            ((middle - left) / span).clamp(0.0, 1.0)
         } else {
            0.0
         };
         let [h, s, l] = hsl(along(stops, t));
         planned.push(Planned {
            id:   glyph.id,
            from: color.map(f32::to_bits),
            to:   [h, s, l, color[3]],
         });
      }
      at = span_end;
   }
   planned
}

/// The color at `t` along `stops`, spaced evenly, as `r, g, b` from 0 to 1.
fn along(stops: &[u32], t: f32) -> [f32; 3] {
   let channels = |rgb: u32| [rgb >> 16, rgb >> 8, rgb].map(|c| (c & 0xFF) as f32 / 255.0);
   match stops {
      [] => [0.0; 3],
      [only] => channels(*only),
      _ => {
         let at = t * (stops.len() - 1) as f32;
         let k = (at.floor() as usize).min(stops.len() - 2);
         let f = at - k as f32;
         let (a, b) = (channels(stops[k]), channels(stops[k + 1]));
         [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * f)
      },
   }
}

/// `r, g, b` from 0 to 1 as hue (in turns), saturation and lightness.
pub fn hsl([r, g, b]: [f32; 3]) -> [f32; 3] {
   let (max, min) = (r.max(g).max(b), r.min(g).min(b));
   let l = (max + min) / 2.0;
   let d = max - min;
   if d <= f32::EPSILON {
      return [0.0, 0.0, l];
   }
   let s = d / (1.0 - (2.0 * l - 1.0).abs());
   let h = if max == r {
      ((g - b) / d).rem_euclid(6.0)
   } else if max == g {
      (b - r) / d + 2.0
   } else {
      (r - g) / d + 4.0
   };
   [h / 6.0, s, l]
}

/// Hue (in turns), saturation and lightness as `0xRRGGBB`.
pub fn rgb([h, s, l]: [f32; 3]) -> u32 {
   let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
   let h = h.rem_euclid(1.0) * 6.0;
   let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
   let (r, g, b) = match h as u32 {
      0 => (c, x, 0.0),
      1 => (x, c, 0.0),
      2 => (0.0, c, x),
      3 => (0.0, x, c),
      4 => (x, 0.0, c),
      _ => (c, 0.0, x),
   };
   let m = l - c / 2.0;
   let byte = |v: f32| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u32;
   (byte(r) << 16) | (byte(g) << 8) | byte(b)
}

/// Reads a `T` at `at`, if it's aligned for one.
///
/// # Safety
///
/// `at`, if aligned, holds a `T`.
unsafe fn read<T: Copy>(at: usize) -> Option<T> {
   // SAFETY: as the caller promised.
   (at != 0 && at.is_multiple_of(align_of::<T>())).then(|| unsafe { *(at as *const T) })
}

/// A line's decoration runs (length, color), glyphs and width.
type Line = (Vec<(u32, [f32; 4])>, Vec<Glyph>, f32);

/// Reads `paint_line`'s runs and glyphs from its arguments.
///
/// # Safety
///
/// `args` is `paint_line`'s second argument.
unsafe fn line(args: usize) -> Option<Line> {
   // SAFETY: `paint_line`'s arguments, line and runs, as the module's notes lay
   // them out.
   unsafe {
      let count = read::<usize>(args + ARGS_RUN_COUNT)?;
      if count == 0 || count > MAX_RUNS {
         return None;
      }
      let base = read::<usize>(args + ARGS_RUNS)?;
      let runs = (0..count)
         .map(|i| {
            let at = base + i * RUN_SIZE;
            Some((
               read::<u32>(at + RUN_LEN)?,
               read::<[f32; 4]>(at + RUN_COLOR)?,
            ))
         })
         .collect::<Option<Vec<_>>>()?;
      if !colors::any_gradient(&runs) {
         return None;
      }
      let layout = read::<usize>(args + ARGS_LAYOUT)?;
      let width = read::<f32>(layout + LAYOUT_WIDTH)?;
      let shaped = read::<usize>(layout + LAYOUT_RUNS)?;
      let shaped_count = read::<usize>(layout + LAYOUT_RUN_COUNT)?;
      if shaped_count > MAX_RUNS {
         return None;
      }
      let mut glyphs = Vec::new();
      for i in 0..shaped_count {
         let run = shaped + i * SHAPED_SIZE;
         let (at, len) = (
            read::<usize>(run + SHAPED_GLYPHS)?,
            read::<usize>(run + SHAPED_GLYPH_COUNT)?,
         );
         if glyphs.len() + len > MAX_GLYPHS {
            return None;
         }
         for g in 0..len {
            let glyph = at + g * GLYPH_SIZE;
            glyphs.push(Glyph {
               x:     read::<f32>(glyph)?,
               index: read::<usize>(glyph + GLYPH_INDEX)?,
               id:    read::<u32>(glyph + GLYPH_ID)?,
            });
         }
      }
      Some((runs, glyphs, width))
   }
}

/// At `paint_line`'s entry: plans the line's gradients.
pub fn on_line(ctx: &mut Context) {
   STATS[0].fetch_add(1, Ordering::Relaxed);
   let planned = if colors::has_gradients() {
      // SAFETY: `x1` is `paint_line`'s arguments at its entry.
      unsafe { line(ctx.x[1] as usize) }
         .map(|(runs, glyphs, width)| plan(&runs, &glyphs, width, colors::gradient))
         .unwrap_or_default()
   } else {
      Vec::new()
   };
   if !planned.is_empty() {
      STATS[1].fetch_add(1, Ordering::Relaxed);
   }
   PLAN.with_borrow_mut(|plan| {
      plan.glyphs = planned;
      plan.next = 0;
   });
}

/// Before each `paint_glyph`, as its color is stored: the glyph's planned
/// color, if it has one.
pub fn on_glyph(ctx: &mut Context) {
   let (low, high) = (
      LOW.load(Ordering::Relaxed) as usize,
      HIGH.load(Ordering::Relaxed) as usize,
   );
   if low > 30 || high > 30 {
      return;
   }
   PLAN.with_borrow_mut(|plan| {
      if plan.glyphs.is_empty() {
         return;
      }
      let id = ctx.x[2] as u32;
      let halves = [ctx.x[low], ctx.x[high]];
      let from = [
         halves[0] as u32,
         (halves[0] >> 32) as u32,
         halves[1] as u32,
         (halves[1] >> 32) as u32,
      ];
      let Some(found) = plan.glyphs[plan.next..]
         .iter()
         .position(|glyph| glyph.id == id && glyph.from == from)
      else {
         STATS[3].fetch_add(1, Ordering::Relaxed);
         return;
      };
      STATS[2].fetch_add(1, Ordering::Relaxed);
      let glyph = plan.glyphs[plan.next + found];
      plan.next += found + 1;
      let bits = glyph.to.map(f32::to_bits).map(u64::from);
      ctx.x[low] = bits[0] | (bits[1] << 32);
      ctx.x[high] = bits[2] | (bits[3] << 32);
   });
}

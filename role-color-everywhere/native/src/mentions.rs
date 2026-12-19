//! Role colors on user mentions in messages.
//!
//! The message renderer builds each mention as an inline element (its text,
//! `@name`, and its style, with the pill's background), then hands it and the
//! user's id to a function that makes it clickable. That function's vtable
//! holds the closure that names the element `user-mention:{id}`, which is how
//! it's found: closure, then the vtable pointing at it, then the one function
//! that loads the vtable.
//!
//! The element arrives as its first argument and the user's id as its second,
//! so its colors are swapped there for the member's role color. Which server
//! that is, the plugin says: the one whose channel is open.

use std::sync::atomic::{
   AtomicU64,
   Ordering,
};

use crate::{
   code::Code,
   colors,
   stub::Context,
};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Found {
   /// The function that makes a mention clickable: `(element, user id, ...)`.
   pub handler: usize,
   /// Where the renderer stores the pill's background into its style, from
   /// `q{PILL_REG}`: the pill is built and drawn from that before the handler
   /// sees the mention.
   pub pill:    usize,
   /// The register holding the mention's node: its kind at `+0x10`, the user's
   /// id at `+0x18`.
   pub node:    usize,
}

/// The id's format piece, as Rust's `format_args!` keeps it: its length, then
/// the text.
const PIECE: &[u8] = b"\x0duser-mention:";
/// How far before a vtable's pointer to the closure the vtable starts.
const VTABLE_REACH: usize = 0x40;

pub fn locate(image: &Code<'_>) -> Result<Found, String> {
   let closures: Vec<_> = image
      .refs_to(&image.find_bytes(PIECE))
      .into_iter()
      .filter_map(|at| image.function_of(at))
      .collect();
   let &[(closure, _)] = &closures[..] else {
      return Err(format!("{} places name user mentions", closures.len()));
   };
   let slots = image.pointers_to(image.addr(closure));
   let targets: Vec<_> = slots
      .iter()
      .flat_map(|&slot| (slot.saturating_sub(VTABLE_REACH)..slot).step_by(8))
      .collect();
   let mut handlers: Vec<_> = image
      .refs_to(&targets)
      .into_iter()
      .filter_map(|at| image.function_of(at).map(|(start, _)| start))
      .collect();
   handlers.sort_unstable();
   handlers.dedup();
   let [handler] = handlers[..] else {
      return Err(format!(
         "{} places look like the mention handler",
         handlers.len()
      ));
   };
   let (pill, node) = pill_site(image, handler).ok_or("no mention pill background")?;
   Ok(Found {
      handler: image.addr(handler),
      pill: image.addr(pill),
      node,
   })
}

/// The pill's background goes into its style as `stur q0, [x8, #imm]`, the
/// padding right after as `fmov s1, #3.0` and `fmov s0, #2.0`; the mention's
/// user id comes from its node as `ldr x20, [xN, #0x18]` before the call to the
/// handler.
fn pill_site(image: &Code<'_>, handler: usize) -> Option<(usize, usize)> {
   let text = &image.text[..];
   let calls: Vec<_> = (0..text.len())
      .filter(|&at| crate::a64::branch(text, at) == Some((true, handler)))
      .collect();
   let &[call] = &calls[..] else {
      return None;
   };
   let (start, _) = image.function_of(call)?;
   let node = (call.saturating_sub(4)..call).find_map(|at| {
      let w = text[at];
      // `ldr xT, [xN, #0x18]`: 64-bit unsigned offset, imm12 = 3.
      (w & 0xFFFF_FC00 == 0xF940_0C00).then_some(((w >> 5) & 31) as usize)
   })?;
   let stores: Vec<_> = (start..call)
      .filter(|&at| {
         let w = text[at];
         w & 0xFFE0_0C1F == 0x3C80_0000
            && text.get(at + 1) == Some(&0x1E21_1001)
            && text.get(at + 2) == Some(&0x1E20_1000)
      })
      .collect();
   match stores[..] {
      [at] => Some((at, node)),
      _ => None,
   }
}

/// Which register holds the pill's background at [`Found::pill`].
pub const PILL_REG: usize = 0;
/// A node's kind, as the renderer keeps it: a user mention is 6.
const KIND: usize = 0x10;
const USER_MENTION: u64 = 6;
const USER: usize = 0x18;
static NODE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(28);

pub fn install(found: &Found) {
   NODE.store(found.node, Ordering::Relaxed);
}

/// Where the pill's background is stored: the member's role color in its place,
/// at [`PILL_ALPHA`], for user mentions.
pub fn on_pill(ctx: &mut Context) {
   let guild = GUILD.load(Ordering::Relaxed);
   let node = ctx.x[NODE.load(Ordering::Relaxed)] as usize;
   if guild == 0 || node == 0 || !node.is_multiple_of(8) {
      return;
   }
   // SAFETY: the renderer reads the node's kind and user id from these offsets
   // itself.
   let (kind, user) = unsafe {
      (
         *((node + KIND) as *const u64),
         *((node + USER) as *const u64),
      )
   };
   if kind != USER_MENTION || user == 0 {
      return;
   }
   let Some(rgb) = colors::member(guild, user) else {
      return;
   };
   let [h, s, l] = hsl(rgb);
   let floats = [h, s, l, PILL_ALPHA].map(f32::to_bits);
   ctx.q[PILL_REG] = floats
      .iter()
      .rev()
      .fold(0u128, |q, &bits| (q << 32) | u128::from(bits));
}

/// The server whose channel is open, which the plugin sends: mentions name only
/// the user.
static GUILD: AtomicU64 = AtomicU64::new(0);

/// Notes the open server, 0 for none (a DM, or mentions turned off). Whether it
/// changed.
pub fn set_guild(guild: u64) -> bool {
   GUILD.swap(guild, Ordering::Relaxed) != guild
}

/// Where the mention's colors are in the element, after its font weight: each
/// an `Option<Hsla>`, a `u32` tag (1 for `Some`) and then hue, saturation,
/// lightness and alpha as `f32`s, hue in turns.
const TEXT: usize = 0x08;
const BACKGROUND: usize = 0x1C;
/// The element's boxed style, which holds the pill's hover look as a tag and
/// two colors: role mentions use tag 0 with a solid color [`PILL_COLOR`] after
/// it, user mentions tag 1 with white text on the app's blurple.
const STYLE: usize = 0x98;
const PILL: usize = 0x20;
const PILL_SOLID: u32 = 0;
const PILL_COLOR: usize = 0x14;
/// How opaque the pill is, as Vencord's role colored mentions draw it; on
/// hover, as Phoenix's role mentions do.
const PILL_ALPHA: f32 = 0.1;
const HOVER_ALPHA: f32 = 0.3;

/// `0xRRGGBB` as hue (in turns), saturation and lightness.
pub fn hsl(rgb: u32) -> [f32; 3] {
   let [r, g, b] = [rgb >> 16, rgb >> 8, rgb].map(|c| (c & 0xFF) as f32 / 255.0);
   let (max, min) = (r.max(g).max(b), r.min(g).min(b));
   let l = (max + min) / 2.0;
   let d = max - min;
   if d == 0.0 {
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

/// Sets the `Option<Hsla>` at `at` to `rgb`, keeping its alpha, if it holds a
/// color.
///
/// # Safety
///
/// `at` is an `Option<Hsla>` the caller may write.
unsafe fn recolor(at: usize, rgb: u32, alpha: Option<f32>) {
   let tag = at as *mut u32;
   let hsla = (at + 4) as *mut [f32; 4];
   // SAFETY: as the caller promised.
   unsafe {
      if *tag != 1 {
         return;
      }
      let alpha = alpha.unwrap_or((*hsla)[3]);
      if !(0.0..=1.0).contains(&alpha) {
         return;
      }
      let [h, s, l] = hsl(rgb);
      *hsla = [h, s, l, alpha];
   }
}

/// At the handler's entry: the mentioned member's role color on the mention's
/// text and pill.
pub fn on_handler(ctx: &mut Context) {
   let guild = GUILD.load(Ordering::Relaxed);
   let (element, user) = (ctx.x[0] as usize, ctx.x[1]);
   if element == 0 {
      return;
   }
   // SAFETY: as below; the style is boxed, so its pointer is null or aligned.
   let style = unsafe { *((element + STYLE) as *const usize) };
   let pill = (style != 0 && style % 8 == 0).then_some(style + PILL);
   if guild == 0 || user == 0 {
      return;
   }
   let Some(rgb) = colors::member(guild, user) else {
      return;
   };
   // SAFETY: the renderer passes the mention element it built on its stack,
   // holding the text and highlight colors where `TEXT` and `BACKGROUND` say
   // and its boxed style at `STYLE`, whose pill it filled in before this; the
   // handler takes it after this.
   unsafe {
      recolor(element + TEXT, rgb, None);
      recolor(element + BACKGROUND, rgb, Some(PILL_ALPHA));
      if let Some(pill) = pill {
         let [h, s, l] = hsl(rgb);
         *((pill + PILL_COLOR) as *mut [f32; 4]) = [h, s, l, HOVER_ALPHA];
         *(pill as *mut u32) = PILL_SOLID;
      }
   }
}

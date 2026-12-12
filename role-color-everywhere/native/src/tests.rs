use std::{
   ptr,
   sync::atomic::{
      AtomicU64,
      Ordering,
   },
};

use phoenix_sigs::index::{
   Index,
   Isa,
};

use crate::{
   code::Code,
   colors,
   gradient,
   member_list,
   mentions,
   stub,
   text_builder,
   voice,
};

/// Runs `check` over Discord's executable from `DISCORD_EXE`, indexed as
/// Sunbird indexes it, as Sunbird's `sigscan check` runs its own locators on
/// each new build: `DISCORD_EXE=<path> cargo test --release -- --ignored`.
fn on_discord(check: impl FnOnce(&Code<'_>)) {
   let path = std::env::var("DISCORD_EXE").expect("DISCORD_EXE names a Discord executable");
   let data = std::fs::read(&path).expect("reading DISCORD_EXE");
   let file = phoenix_sigs::file::BinaryFile::parse(&path, &data).expect("parsing DISCORD_EXE");
   let index = Index::new(file.image(), Isa::HOST);
   check(&Code::new(&index, file.image()).expect("Discord's code"));
}

/// The build these were written against (Phoenix 2498, Sunbird 0.8.1), when
/// `DISCORD_BUILD` says so: its addresses and registers are checked too.
fn known_build() -> bool {
   std::env::var("DISCORD_BUILD").is_ok_and(|build| build == "2498")
}

#[test]
#[ignore = "needs a Discord executable in DISCORD_EXE"]
fn locates_the_member_list_role_headers() {
   on_discord(|image| {
      let found = member_list::locate(image).expect("found once");
      eprintln!(
         "member list: row in x{}, color spilled at {:#x} from w{}, group id at {:#x}",
         found.row_reg,
         found.site,
         found.color_reg,
         found.id_ptr - 8,
      );
      if known_build() {
         assert_eq!(found.row_reg, 26);
         assert_eq!(found.site, 0x1_03C7_3D30);
         assert_eq!(found.color_reg, 20);
         assert_eq!((found.id_ptr, found.id_len), (0x58, 0x60));
      }
   });
}

#[test]
#[ignore = "needs a Discord executable in DISCORD_EXE"]
fn locates_the_voice_user_names() {
   on_discord(|image| {
      let found = voice::locate(image).expect("found once");
      eprintln!(
         "voice: color spilled at {:#x} from w{}, server at sp+{:#x}, user at sp+{:#x}, painted \
          at {:#x}",
         found.site, found.color_reg, found.guild, found.user, found.paint,
      );
      if known_build() {
         assert_eq!(found.site, 0x1_0345_E3F8);
         assert_eq!(found.paint, 0x1_0343_21DC);
         assert_eq!(found.color_reg, 8);
         assert_eq!((found.guild, found.user), (0x18, 0x58));
      }
   });
}

/// `found` as a later start gets it back from Sunbird's cache.
fn reloaded<T: serde::Serialize + serde::de::DeserializeOwned>(found: T) -> T {
   let json = serde_json::to_vec(&found).expect("saving");
   serde_json::from_slice(&json).expect("loading")
}

#[test]
#[ignore = "needs a Discord executable in DISCORD_EXE"]
fn locates_reactor_and_voter_names() {
   on_discord(|image| {
      let found = reloaded(text_builder::locate(image).expect("the builder"));
      eprintln!(
         "text builder: color at {:#x} from w{}, reactors {:x?}, voters {:x?}",
         found.site,
         found.color_reg,
         found.reactors.as_ref().map(|c| (c.ret, c.source)),
         found.voters.as_ref().map(|c| (c.ret, c.source)),
      );
      if known_build() {
         assert_eq!(found.site, 0x1_0419_CBB8);
         assert_eq!(found.color_reg, 19);
         assert_eq!(
            (found.saves[&29], found.saves[&30], found.saves[&22]),
            (0xB0, 0xB8, 0x90)
         );
         let reactors = found.reactors.expect("reactors");
         assert_eq!(reactors.ret, 0x1_0223_74F0);
         assert_eq!(reactors.source, text_builder::Source::Frame(0xA0));
         let voters = found.voters.expect("voters");
         assert_eq!(voters.ret, 0x1_03FA_C418);
         assert_eq!(voters.source, text_builder::Source::Reg(22, 0x10));
      }
   });
}

/// A group header row as the renderer gets it: tag 0, and the id `String` at
/// 0x50.
#[repr(C)]
struct Row {
   tag:    u8,
   _pad:   [u8; 0x4F],
   id_cap: usize,
   id_ptr: *const u8,
   id_len: usize,
}

fn header(id: &'static str) -> Row {
   Row {
      tag:    0,
      _pad:   [0; 0x4F],
      id_cap: id.len(),
      id_ptr: id.as_ptr(),
      id_len: id.len(),
   }
}

fn context() -> stub::Context {
   // SAFETY: all zeroes is a valid `Context`.
   unsafe { std::mem::zeroed() }
}

#[test]
fn colors_a_role_header_and_nothing_else() {
   member_list::install(&member_list::Found {
      row_reg:   26,
      site:      0,
      color_reg: 20,
      id_ptr:    0x58,
      id_len:    0x60,
   });
   colors::set_roles("1234567890123456789:e91e63");
   let theme = 0x9499_9EFF;
   let run = |row: &Row| {
      let mut ctx = context();
      ctx.x[26] = ptr::from_ref(row) as u64;
      ctx.x[20] = theme;
      member_list::on_color(&mut ctx);
      ctx.x[20]
   };
   assert_eq!(run(&header("1234567890123456789")), 0xE91E_63FF);
   assert_eq!(run(&header("online")), theme);
   assert_eq!(run(&header("42")), theme);
   let mut member = header("1234567890123456789");
   member.tag = 1;
   assert_eq!(run(&member), theme);
}

/// Where `capture` puts the registers it gets.
static CAPTURED: [AtomicU64; 31] = [const { AtomicU64::new(0) }; 31];

/// Stands in for a hooked function's original: saves `x0` to `x30` in
/// `CAPTURED` and returns.
#[unsafe(naked)]
unsafe extern "C" fn capture() {
   core::arch::naked_asm!(
      "adrp x17, {captured}@PAGE",
      "add x17, x17, {captured}@PAGEOFF",
      "stp x0, x1, [x17, #0x00]",
      "stp x2, x3, [x17, #0x10]",
      "stp x4, x5, [x17, #0x20]",
      "stp x6, x7, [x17, #0x30]",
      "stp x8, x9, [x17, #0x40]",
      "stp x10, x11, [x17, #0x50]",
      "stp x12, x13, [x17, #0x60]",
      "stp x14, x15, [x17, #0x70]",
      "str x16, [x17, #0x80]",
      "stp x18, x19, [x17, #0x90]",
      "stp x20, x21, [x17, #0xa0]",
      "stp x22, x23, [x17, #0xb0]",
      "stp x24, x25, [x17, #0xc0]",
      "stp x26, x27, [x17, #0xd0]",
      "stp x28, x29, [x17, #0xe0]",
      "str x30, [x17, #0xf0]",
      "ret",
      captured = sym CAPTURED,
   )
}

/// Loads `n` into each `xn` it may (`x0` to `x16`, `x19` to `x28`) and calls
/// site 7's stub.
#[unsafe(naked)]
unsafe extern "C" fn drive() {
   core::arch::naked_asm!(
      "stp x29, x30, [sp, #-0x60]!",
      "mov x29, sp",
      "stp x19, x20, [sp, #0x10]",
      "stp x21, x22, [sp, #0x20]",
      "stp x23, x24, [sp, #0x30]",
      "stp x25, x26, [sp, #0x40]",
      "stp x27, x28, [sp, #0x50]",
      "mov x0, #0", "mov x1, #1", "mov x2, #2", "mov x3, #3", "mov x4, #4", "mov x5, #5",
      "mov x6, #6", "mov x7, #7", "mov x8, #8", "mov x9, #9", "mov x10, #10", "mov x11, #11",
      "mov x12, #12", "mov x13, #13", "mov x14, #14", "mov x15, #15", "mov x16, #16",
      "mov x19, #19", "mov x20, #20", "mov x21, #21", "mov x22, #22", "mov x23, #23",
      "mov x24, #24", "mov x25, #25", "mov x26, #26", "mov x27, #27", "mov x28, #28",
      "bl {stub}",
      "ldp x19, x20, [sp, #0x10]",
      "ldp x21, x22, [sp, #0x20]",
      "ldp x23, x24, [sp, #0x30]",
      "ldp x25, x26, [sp, #0x40]",
      "ldp x27, x28, [sp, #0x50]",
      "ldp x29, x30, [sp], #0x60",
      "ret",
      stub = sym stub_7,
   )
}

use crate::stub::stub_7;

#[test]
fn the_stub_keeps_registers_but_what_its_handler_changes() {
   let site = &stub::SITE[7];
   site.original.store(capture as *mut _, Ordering::Release);
   site.set_handler(|ctx| {
      assert_eq!(ctx.x[20], 20);
      ctx.x[20] = 0xABCD;
   });
   // SAFETY: `drive` saves what it clobbers, and the stub returns through
   // `capture`.
   unsafe { drive() };
   for reg in (0..=16).chain(19..=28) {
      let want = if reg == 20 { 0xABCD } else { reg as u64 };
      assert_eq!(CAPTURED[reg].load(Ordering::Relaxed), want, "x{reg}");
   }
}

#[test]
fn colors_voice_users_in_servers_once_known() {
   let _serial = colors::SERIAL
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
   colors::take_wanted();
   voice::install(&voice::Found {
      site:      0,
      color_reg: 8,
      guild:     0x18,
      user:      0x58,
      paint:     0,
   });
   /// A context and, past the stub's frame, the builder's own stack.
   #[repr(C, align(16))]
   struct Frame([u8; 0x1000]);
   let theme = 0xDBDE_E1CC;
   let run = |guild: Option<u64>, user: u64| {
      let mut frame = Frame([0; 0x1000]);
      let base = frame.0.as_mut_ptr();
      // SAFETY: inside `frame`, which holds a `Context` at its start.
      unsafe {
         let sp = base.add(0x390);
         *sp.add(0x18).cast::<u32>() = u32::from(guild.is_some());
         *sp.add(0x20).cast::<u64>() = guild.unwrap_or(0);
         *sp.add(0x58).cast::<u64>() = user;
         let ctx = &mut *base.cast::<stub::Context>();
         ctx.x[8] = theme;
         voice::on_color(ctx);
         ctx.x[8]
      }
   };
   assert_eq!(run(Some(777), 888), theme);
   assert_eq!(colors::take_wanted(), "777:888");
   colors::set_members("777:888:3498db,777:999:0", false);
   assert_eq!(run(Some(777), 888), 0x3498_DBFE);
   assert_eq!(run(Some(777), 999), theme);
   assert_eq!(run(None, 888), theme);
   assert_eq!(colors::take_wanted(), "");
}

#[test]
fn colors_reactors_and_voters_by_caller() {
   use text_builder::{
      Caller,
      Source,
   };
   let _serial = colors::SERIAL
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
   colors::take_wanted();
   let found = text_builder::Found {
      site:      0,
      color_reg: 19,
      saves:     [(29, 0xB0), (30, 0xB8), (22, 0x90)].into_iter().collect(),
      reactors:  Err(String::new()),
      voters:    Err(String::new()),
   };
   let reactors = Caller {
      ret:    0x1000,
      source: Source::Frame(0xA0),
      server: text_builder::REACTORS,
   };
   let voters = Caller {
      ret:    0x2000,
      source: Source::Reg(22, 0x10),
      server: text_builder::VOTERS,
   };
   text_builder::install(&found, vec![reactors, voters]);
   #[repr(C, align(16))]
   struct Frame([u8; 0x1000]);
   let theme = 0xF2F3_F5FF;
   // The builder's frame past the stub's, the reactor caller's frame above it,
   // and a voter.
   let run = |lr: usize, user: u64| {
      let mut frame = Frame([0; 0x1000]);
      let voter = [0u64, 0, user];
      let base = frame.0.as_mut_ptr();
      // SAFETY: inside `frame`.
      unsafe {
         let sp = base.add(0x390);
         let caller_fp = sp.add(0x400);
         *caller_fp.sub(0xA0).cast::<u64>() = user;
         *sp.add(0xB0).cast::<usize>() = caller_fp as usize;
         *sp.add(0xB8).cast::<usize>() = lr;
         *sp.add(0x90).cast::<usize>() = voter.as_ptr() as usize;
         let ctx = &mut *base.cast::<stub::Context>();
         ctx.x[19] = theme;
         text_builder::on_color(ctx);
         ctx.x[19]
      }
   };
   assert_eq!(run(0x1000, 55), theme);
   assert_eq!(run(0x2000, 66), theme);
   assert_eq!(run(0x3000, 77), theme);
   let mut wanted: Vec<_> = colors::take_wanted()
      .split(',')
      .map(str::to_owned)
      .collect();
   wanted.sort();
   assert_eq!(wanted, ["0:55", "1:66"]);
   colors::set_members("0:55:ff0000,1:66:00ff00", false);
   assert_eq!(run(0x1000, 55), 0xFF00_00FF);
   assert_eq!(run(0x2000, 66), 0x00FF_00FF);
   assert_eq!(run(0x3000, 55), theme);
}

#[test]
#[ignore = "needs a Discord executable in DISCORD_EXE"]
fn locates_the_mention_handler() {
   on_discord(|image| {
      let found = mentions::locate(image).expect("found once");
      eprintln!(
         "mentions: handler {:#x}, pill {:#x} (node x{})",
         found.handler, found.pill, found.node
      );
      if known_build() {
         assert_eq!(found.handler, 0x1_03EF_30E0);
         assert_eq!((found.pill, found.node), (0x1_0407_B440, 28));
      }
   });
}

#[test]
fn colors_mentions_in_the_open_server() {
   let _serial = colors::SERIAL
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
   colors::take_wanted();
   // The theme's mention: text hsl(229, 97%, 77%) and its pill at alpha 0.24.
   let theme = |element: &mut [u8; 0xA8]| {
      element[0x58..0x5C].copy_from_slice(&1u32.to_le_bytes());
      for (i, v) in [0.637f32, 0.966, 0.770, 1.0].iter().enumerate() {
         element[0x5C + i * 4..0x60 + i * 4].copy_from_slice(&v.to_le_bytes());
      }
      element[0x6C..0x70].copy_from_slice(&1u32.to_le_bytes());
      for (i, v) in [0.653f32, 0.856, 0.647, 0.239].iter().enumerate() {
         element[0x70 + i * 4..0x74 + i * 4].copy_from_slice(&v.to_le_bytes());
      }
   };
   // The element's boxed style, its pill the app's blurple (tag 1, two colors).
   #[repr(C, align(8))]
   struct Style([u8; 0x80]);
   let run = |user: u64| {
      let mut element = [0u8; 0xA8];
      theme(&mut element);
      let mut style = Box::new(Style([0; 0x80]));
      style.0[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
      for (i, v) in [0.653f32, 0.856, 0.647, 1.0].iter().enumerate() {
         style.0[0x34 + i * 4..0x38 + i * 4].copy_from_slice(&v.to_le_bytes());
      }
      let at = std::ptr::from_mut(&mut *style) as u64;
      element[0x98..0xA0].copy_from_slice(&at.to_le_bytes());
      let mut ctx = context();
      ctx.x[0] = element.as_mut_ptr() as u64;
      ctx.x[1] = user;
      mentions::on_handler(&mut ctx);
      let f = |at: usize| f32::from_le_bytes(element[at..at + 4].try_into().unwrap());
      let p = |at: usize| f32::from_le_bytes(style.0[at..at + 4].try_into().unwrap());
      let tag = u32::from_le_bytes(style.0[0x20..0x24].try_into().unwrap());
      (
         [f(0x5C), f(0x60), f(0x64), f(0x68)],
         [f(0x70), f(0x74), f(0x78), f(0x7C)],
         (tag, [p(0x34), p(0x38), p(0x3C), p(0x40)]),
      )
   };
   mentions::set_guild(0);
   let untouched = run(5151);
   assert_eq!(colors::take_wanted(), "");
   mentions::set_guild(4242);
   assert_eq!(run(5151), untouched);
   assert_eq!(colors::take_wanted(), "4242:5151");
   // Pure red: hue 0, full saturation, half lightness; the text keeps its
   // alpha, and the hover look turns solid at the role mention's.
   colors::set_members("4242:5151:ff0000", false);
   let (text, highlight, pill) = run(5151);
   assert_eq!(text, [0.0, 1.0, 0.5, 1.0]);
   assert_eq!(highlight, [0.0, 1.0, 0.5, 0.1]);
   assert_eq!(pill, (0, [0.0, 1.0, 0.5, 0.3]));
   mentions::set_guild(0);
   assert_eq!(run(5151), untouched);
}

#[test]
fn colors_the_pills_of_user_mentions() {
   let _serial = colors::SERIAL
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
   let found = mentions::Found {
      handler: 0,
      pill:    0,
      node:    28,
   };
   mentions::install(&found);
   colors::set_members("6161:7171:ff0000", false);
   let blurple = 0x3E74_C7F5_3F25_A5A6_3F5B_0640_3F27_0F9F_u128;
   let run = |kind: u64, user: u64| {
      let node: Box<[u64; 4]> = Box::new([0, 0, kind, user]);
      let mut ctx = context();
      ctx.x[28] = node.as_ptr() as u64;
      ctx.q[mentions::PILL_REG] = blurple;
      mentions::on_pill(&mut ctx);
      let q = ctx.q[mentions::PILL_REG];
      [0, 1, 2, 3].map(|i| f32::from_bits((q >> (32 * i)) as u32))
   };
   mentions::set_guild(6161);
   assert_eq!(run(6, 7171), [0.0, 1.0, 0.5, 0.1]);
   let untouched = [0, 1, 2, 3].map(|i| f32::from_bits((blurple >> (32 * i)) as u32));
   // A role or channel mention, someone with no color known, or no server open:
   // as it was.
   assert_eq!(run(5, 7171), untouched);
   assert_eq!(run(6, 8181), untouched);
   mentions::set_guild(0);
   assert_eq!(run(6, 7171), untouched);
   colors::take_wanted();
}

#[test]
fn converts_colors_to_hsl() {
   let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.002);
   assert!(close(mentions::hsl(0x00FF00), [1.0 / 3.0, 1.0, 0.5]));
   assert!(close(mentions::hsl(0x3498DB), [
      204.0 / 360.0,
      0.698,
      0.531
   ]));
   assert!(close(mentions::hsl(0xFF00FF), [300.0 / 360.0, 1.0, 0.5]));
   assert!(close(mentions::hsl(0x808080), [0.0, 0.0, 0.502]));
}

#[test]
fn paints_marked_voice_names_when_not_speaking() {
   let run = |color: u32, speaking: u64| {
      let mut ctx = context();
      ctx.x[1] = speaking;
      ctx.x[2] = std::ptr::from_ref(&color) as u64;
      voice::on_paint(&mut ctx);
      ctx.x[1]
   };
   assert_eq!(run(0x3498_DBFE, 0), 1);
   assert_eq!(run(0x3498_DBFE, 1), 1);
   assert_eq!(run(0xDCDC_DFFF, 0), 0);
   assert_eq!(run(0xDCDC_DFFF, 1), 1);
}

#[test]
#[ignore = "needs a Discord executable in DISCORD_EXE"]
fn locates_the_plain_role_headers() {
   on_discord(|image| {
      let found = member_list::locate_plain(image).expect("found once");
      eprintln!(
         "plain headers: id spilled at {:#x} from x{}/x{}, color passed at {:#x}",
         found.id_site, found.id_ptr, found.id_len, found.color_site
      );
      if known_build() {
         assert_eq!(found.id_site, 0x1_03C5_B2D0);
         assert_eq!((found.id_ptr, found.id_len), (22, 24));
         assert_eq!(found.color_site, 0x1_03C5_B770);
      }
   });
}

#[test]
fn colors_plain_role_headers() {
   let _serial = colors::SERIAL
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
   member_list::install_plain(&member_list::Plain {
      id_site:    0,
      id_ptr:     22,
      id_len:     24,
      color_site: 0,
   });
   colors::set_roles("424242:3498db");
   let run = |id: &[u8], theme: u64| {
      let mut ctx = context();
      ctx.x[22] = id.as_ptr() as u64;
      ctx.x[24] = id.len() as u64;
      member_list::on_plain_id(&mut ctx);
      ctx.x[1] = theme;
      member_list::on_plain_color(&mut ctx);
      ctx.x[1]
   };
   assert_eq!(run(b"424242", 0xDBDE_E1CC), 0x3498_DBCC);
   assert_eq!(run(b"online", 0xDBDE_E1CC), 0xDBDE_E1CC);
   assert_eq!(run(b"777", 0xDBDE_E1CC), 0xDBDE_E1CC);
   // Without a header noted first, nothing changes.
   let mut ctx = context();
   ctx.x[1] = 0xDBDE_E1CC;
   member_list::on_plain_color(&mut ctx);
   assert_eq!(ctx.x[1], 0xDBDE_E1CC);
}

#[test]
#[ignore = "needs a Discord executable in DISCORD_EXE"]
fn locates_the_line_painter() {
   on_discord(|image| {
      let found = gradient::locate(image).expect("found once");
      eprintln!(
         "gradients: line {:#x}, glyph {:#x}",
         found.line, found.glyph
      );
      if known_build() {
         assert_eq!(
            (found.line, found.glyph, found.low, found.high),
            (0x1_06AD_73A8, 0x1_06AD_7D10, 9, 8)
         );
      }
   });
}

#[test]
fn plans_gradients_across_role_colored_runs() {
   let red = [0.0f32, 1.0, 0.5, 0.8];
   let gray = [0.6f32, 0.04, 0.52, 1.0];
   let stops = |color: [f32; 4]| (color == red).then(|| vec![0xFF_0000, 0x00_00FF]);
   // "ab" in gray, then "cdef" in red over x 20..60, then nothing: the line is
   // 60 wide.
   let runs = [(2, gray), (4, red)];
   let glyphs: Vec<_> = (0..6)
      .map(|i| {
         gradient::Glyph {
            x:     i as f32 * 10.0,
            index: i,
            id:    100 + i as u32,
         }
      })
      .collect();
   let planned = gradient::plan(&runs, &glyphs, 60.0, stops);
   assert_eq!(planned.iter().map(|glyph| glyph.id).collect::<Vec<_>>(), [
      102, 103, 104, 105
   ]);
   assert!(
      planned
         .iter()
         .all(|glyph| glyph.from == red.map(f32::to_bits) && glyph.to[3] == 0.8)
   );
   // Middles at 1/8, 3/8, 5/8, 7/8 of the way from red to blue.
   let rgbs: Vec<u32> = planned
      .iter()
      .map(|glyph| gradient::rgb([glyph.to[0], glyph.to[1], glyph.to[2]]))
      .collect();
   assert_eq!(rgbs, [0xDF_0020, 0x9F_0060, 0x60_009F, 0x20_00DF]);
   assert!(gradient::plan(&[(6, gray)], &glyphs, 60.0, stops).is_empty());
}

#[test]
fn matches_gradient_roles_by_primary_color() {
   let _serial = colors::SERIAL
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
   assert_eq!(
      colors::set_gradients("aa3b3b:ff4848,bad,000000:595959,d4bf3d:fff890:123456"),
      2
   );
   let [h, s, l] = gradient::hsl([
      0xAA as f32 / 255.0,
      0x3B as f32 / 255.0,
      0x3B as f32 / 255.0,
   ]);
   assert_eq!(
      colors::gradient([h, s, l, 1.0]),
      Some(vec![0xAA_3B3B, 0xFF_4848])
   );
   assert_eq!(colors::gradient([0.5, 0.5, 0.5, 1.0]), None);
   assert!(colors::has_gradients());
   assert_eq!(colors::set_gradients(""), 0);
   assert!(!colors::has_gradients());
}

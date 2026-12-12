use super::*;

/// The locator on a Discord executable from disk, as Sunbird's `sigscan
/// check` runs its own on each new build:
/// `DISCORD_EXE=<path> cargo test --release -- --ignored`.
/// `DISCORD_BUILD=2498` also checks the address in the build this was written
/// against (Phoenix 2498, Sunbird 0.8.1).
#[test]
#[ignore = "needs a Discord executable in DISCORD_EXE"]
fn locates_the_hover_bar_builder_in_discord() {
   use phoenix_sigs::index::{
      Index,
      Isa,
   };

   let path = std::env::var("DISCORD_EXE").expect("DISCORD_EXE names a Discord executable");
   let data = std::fs::read(&path).expect("reading DISCORD_EXE");
   let file = phoenix_sigs::file::BinaryFile::parse(&path, &data).expect("parsing DISCORD_EXE");
   let index = Index::new(file.image(), Isa::HOST);
   let code = Code::new(&index, file.image()).expect("Discord's code");
   let found = locate(&code).expect("found once");
   eprintln!("hover bar button builder at {found:#x}");
   if std::env::var("DISCORD_BUILD").is_ok_and(|build| build == "2498") {
      assert_eq!(found, 0x1_062B_9D1C);
   }
}

static PTR: u8 = 0;

/// Stands in for Phoenix's builder: kinds 1 and 3 with Shift, none without, and
/// flags that say which way it ran.
unsafe extern "C" fn fake(
   _state: *const c_void,
   shift: u32,
   copy_id: u32,
   _no_bookmark: u32,
) -> Buttons {
   if shift & 1 != 0 {
      Buttons {
         extras: [8, &raw const PTR as usize, 2 + copy_id as usize],
         flags:  [1, 0, 1, 1, 1, 0, 0, 0],
      }
   } else {
      Buttons {
         extras: [0, 1, 0],
         flags:  [0, 1, 1, 1, 0, 1, 0, 0],
      }
   }
}

#[test]
fn builds_the_shift_bar_either_way() {
   ORIGINAL.store(fake as *mut c_void, Ordering::Release);
   // SAFETY: `fake` has `Build`'s signature.
   let plain = unsafe { build(ptr::null(), 0, 1, 0) };
   assert_eq!(plain.extras, [8, &raw const PTR as usize, 3]);
   assert_eq!(plain.flags, [1, 0, 1, 1, 1, 0, 0, 0]);
   // SAFETY: as above.
   let held = unsafe { build(ptr::null(), 1, 0, 0) };
   assert_eq!(held.extras, [8, &raw const PTR as usize, 2]);
   assert_eq!(held.flags, [1, 0, 1, 1, 1, 0, 0, 0]);
}

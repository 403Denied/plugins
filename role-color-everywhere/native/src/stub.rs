//! Hooks on single instructions inside Discord's functions.
//!
//! Sunbird hooks with `ShadowHook`, which puts a branch to an island in place
//! of the target's first instruction; the island jumps to the detour through
//! `x17`, and the original (a trampoline running the displaced instruction,
//! then jumping back) takes `x17` again. So a hook can sit on any instruction
//! whose function has nothing live in `x17` there.
//!
//! Each site's detour is a stub that saves every register and the flags into a
//! [`Context`] on the stack, below the 128-byte red zone, calls the site's
//! handler with it, puts the registers back as the handler left them, and jumps
//! to the original.

use std::{
   ffi::c_void,
   sync::atomic::{
      AtomicPtr,
      AtomicUsize,
      Ordering,
   },
};

/// The registers at the hooked instruction, as a handler sees and changes them.
#[repr(C)]
pub struct Context {
   /// `x0` to `x30`.
   pub x:    [u64; 31],
   pub nzcv: u64,
   pub q:    [u128; 32],
   /// Where the stub goes on to: the site's original.
   pub jump: u64,
   _pad:     u64,
}

const _: () = assert!(std::mem::size_of::<Context>() == 0x310);

impl Context {
   /// The hooked function's `sp`, which the stub lowered to make room for the
   /// context.
   pub fn sp(&self) -> usize {
      std::ptr::from_ref(self) as usize + FRAME
   }
}

/// How far the stub lowers `sp`: the context below the red zone.
const FRAME: usize = 0x390;

pub type Handler = fn(&mut Context);

pub struct Site {
   /// The original, which Sunbird writes before it writes the jump.
   pub original: AtomicPtr<c_void>,
   handler:      AtomicUsize,
}

impl Site {
   const fn new() -> Self {
      Self {
         original: AtomicPtr::new(std::ptr::null_mut()),
         handler:  AtomicUsize::new(0),
      }
   }

   pub fn set_handler(&self, handler: Handler) {
      self.handler.store(handler as usize, Ordering::Release);
   }
}

pub const SITES: usize = 10;
pub static SITE: [Site; SITES] = [const { Site::new() }; SITES];

/// Runs site `site`'s handler on the registers the stub saved.
unsafe extern "C" fn dispatch(ctx: *mut Context, site: usize) {
   // SAFETY: the stub passes the context it saved on its own stack.
   let ctx = unsafe { &mut *ctx };
   let Some(site) = SITE.get(site) else {
      return;
   };
   ctx.jump = site.original.load(Ordering::Acquire) as u64;
   let handler = site.handler.load(Ordering::Acquire);
   if handler != 0 {
      // SAFETY: `handler` only ever holds a `Handler`.
      let handler: Handler = unsafe { std::mem::transmute(handler) };
      handler(ctx);
   }
}

macro_rules! stubs {
   ($($name:ident = $site:literal,)*) => {
      $(
         #[unsafe(naked)]
         pub(crate) unsafe extern "C" fn $name() {
            core::arch::naked_asm!(
               "sub sp, sp, #0x390",
               "stp x0, x1, [sp, #0x00]",
               "stp x2, x3, [sp, #0x10]",
               "stp x4, x5, [sp, #0x20]",
               "stp x6, x7, [sp, #0x30]",
               "stp x8, x9, [sp, #0x40]",
               "stp x10, x11, [sp, #0x50]",
               "stp x12, x13, [sp, #0x60]",
               "stp x14, x15, [sp, #0x70]",
               "stp x16, x17, [sp, #0x80]",
               "stp x18, x19, [sp, #0x90]",
               "stp x20, x21, [sp, #0xa0]",
               "stp x22, x23, [sp, #0xb0]",
               "stp x24, x25, [sp, #0xc0]",
               "stp x26, x27, [sp, #0xd0]",
               "stp x28, x29, [sp, #0xe0]",
               "mrs x0, nzcv",
               "stp x30, x0, [sp, #0xf0]",
               "stp q0, q1, [sp, #0x100]",
               "stp q2, q3, [sp, #0x120]",
               "stp q4, q5, [sp, #0x140]",
               "stp q6, q7, [sp, #0x160]",
               "stp q8, q9, [sp, #0x180]",
               "stp q10, q11, [sp, #0x1a0]",
               "stp q12, q13, [sp, #0x1c0]",
               "stp q14, q15, [sp, #0x1e0]",
               "stp q16, q17, [sp, #0x200]",
               "stp q18, q19, [sp, #0x220]",
               "stp q20, q21, [sp, #0x240]",
               "stp q22, q23, [sp, #0x260]",
               "stp q24, q25, [sp, #0x280]",
               "stp q26, q27, [sp, #0x2a0]",
               "stp q28, q29, [sp, #0x2c0]",
               "stp q30, q31, [sp, #0x2e0]",
               "mov x0, sp",
               "mov x1, #{site}",
               "bl {dispatch}",
               "ldp q0, q1, [sp, #0x100]",
               "ldp q2, q3, [sp, #0x120]",
               "ldp q4, q5, [sp, #0x140]",
               "ldp q6, q7, [sp, #0x160]",
               "ldp q8, q9, [sp, #0x180]",
               "ldp q10, q11, [sp, #0x1a0]",
               "ldp q12, q13, [sp, #0x1c0]",
               "ldp q14, q15, [sp, #0x1e0]",
               "ldp q16, q17, [sp, #0x200]",
               "ldp q18, q19, [sp, #0x220]",
               "ldp q20, q21, [sp, #0x240]",
               "ldp q22, q23, [sp, #0x260]",
               "ldp q24, q25, [sp, #0x280]",
               "ldp q26, q27, [sp, #0x2a0]",
               "ldp q28, q29, [sp, #0x2c0]",
               "ldp q30, q31, [sp, #0x2e0]",
               "ldp x30, x0, [sp, #0xf0]",
               "msr nzcv, x0",
               "ldr x17, [sp, #0x300]",
               "ldp x0, x1, [sp, #0x00]",
               "ldp x2, x3, [sp, #0x10]",
               "ldp x4, x5, [sp, #0x20]",
               "ldp x6, x7, [sp, #0x30]",
               "ldp x8, x9, [sp, #0x40]",
               "ldp x10, x11, [sp, #0x50]",
               "ldp x12, x13, [sp, #0x60]",
               "ldp x14, x15, [sp, #0x70]",
               "ldr x16, [sp, #0x80]",
               "ldp x18, x19, [sp, #0x90]",
               "ldp x20, x21, [sp, #0xa0]",
               "ldp x22, x23, [sp, #0xb0]",
               "ldp x24, x25, [sp, #0xc0]",
               "ldp x26, x27, [sp, #0xd0]",
               "ldp x28, x29, [sp, #0xe0]",
               "add sp, sp, #0x390",
               "br x17",
               site = const $site,
               dispatch = sym dispatch,
            )
         }
      )*

      /// Each site's stub, by site number.
      pub fn stub(site: usize) -> Option<*mut c_void> {
         match site {
            $($site => Some($name as *mut c_void),)*
            _ => None,
         }
      }
   };
}

stubs! {
   stub_0 = 0,
   stub_1 = 1,
   stub_2 = 2,
   stub_3 = 3,
   stub_4 = 4,
   stub_5 = 5,
   stub_6 = 6,
   stub_7 = 7,
   stub_8 = 8,
   stub_9 = 9,
}

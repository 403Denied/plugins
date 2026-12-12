//! The few arm64 instructions the locators read.

pub const SP: u32 = 31;

/// `adrp xN, page`: `(N, page offset from the instruction's page)`.
pub fn adrp(word: u32) -> Option<(u32, i64)> {
   if word & 0x9F00_0000 != 0x9000_0000 {
      return None;
   }
   let imm = i64::from((((word >> 5) & 0x7_FFFF) << 2) | ((word >> 29) & 3));
   let imm = if imm & (1 << 20) != 0 {
      imm - (1 << 21)
   } else {
      imm
   };
   Some((word & 31, imm << 12))
}

/// `add xD, xN, #imm` (64-bit, immediate): `(D, N, imm)`.
pub fn add_imm(word: u32) -> Option<(u32, u32, u64)> {
   if word & 0xFF80_0000 != 0x9100_0000 {
      return None;
   }
   let shift = if word & (1 << 22) != 0 { 12 } else { 0 };
   Some((
      word & 31,
      (word >> 5) & 31,
      u64::from((word >> 10) & 0xFFF) << shift,
   ))
}

/// `ldr wT, [xN, #off]` (32-bit, unsigned offset): `(T, N, off)`.
pub fn ldr_w(word: u32) -> Option<(u32, u32, u32)> {
   (word & 0xFFC0_0000 == 0xB940_0000).then_some((
      word & 31,
      (word >> 5) & 31,
      ((word >> 10) & 0xFFF) * 4,
   ))
}

/// `str wT, [xN, #off]` (32-bit, unsigned offset): `(T, N, off)`.
pub fn str_w(word: u32) -> Option<(u32, u32, u32)> {
   (word & 0xFFC0_0000 == 0xB900_0000).then_some((
      word & 31,
      (word >> 5) & 31,
      ((word >> 10) & 0xFFF) * 4,
   ))
}

/// `ldp xT, xT2, [xN, #off]` (64-bit, signed offset): `(T, T2, N, off)`.
pub fn ldp_x(word: u32) -> Option<(u32, u32, u32, i32)> {
   if word & 0xFFC0_0000 != 0xA940_0000 {
      return None;
   }
   let imm = ((word >> 15) & 0x7F) as i32;
   let imm = if imm & 0x40 != 0 { imm - 0x80 } else { imm };
   Some((word & 31, (word >> 10) & 31, (word >> 5) & 31, imm * 8))
}

/// `mov xD, xM` (`orr xD, xzr, xM`): `(D, M)`.
pub fn mov_x(word: u32) -> Option<(u32, u32)> {
   (word & 0xFFE0_FFE0 == 0xAA00_03E0).then_some((word & 31, (word >> 16) & 31))
}

/// `bl`, `blr`.
pub fn is_call(word: u32) -> bool {
   word & 0xFC00_0000 == 0x9400_0000 || word & 0xFFFF_FC1F == 0xD63F_0000
}

/// `b`, `br`, `ret`: control doesn't fall through.
pub fn ends_block(word: u32) -> bool {
   word & 0xFC00_0000 == 0x1400_0000
      || word & 0xFFFF_FC1F == 0xD61F_0000
      || word & 0xFFFF_FC1F == 0xD65F_0000
}

/// Whether `word` may name `reg` in any of the register fields most
/// instructions use. Branches with an immediate are left out, so this errs on
/// the side of yes.
pub fn may_use(word: u32, reg: u32) -> bool {
   let branch_imm = word & 0x7C00_0000 == 0x1400_0000 || word & 0xFF00_0010 == 0x5400_0000;
   !branch_imm && [0, 5, 10, 16].iter().any(|&at| (word >> at) & 31 == reg)
}

/// Whether the hook's island can take `x17` at `text[at]`: nothing from there
/// to the next call or jump reads it, and a call leaves it undefined anyway.
pub fn x17_free(text: &[u32], at: usize) -> bool {
   for &word in text.iter().skip(at).take(64) {
      if may_use(word, 17) {
         return false;
      }
      if is_call(word) || ends_block(word) {
         return true;
      }
   }
   false
}

/// `ldr xT, [xN, #off]` (64-bit, unsigned offset): `(T, N, off)`.
pub fn ldr_x(word: u32) -> Option<(u32, u32, u32)> {
   (word & 0xFFC0_0000 == 0xF940_0000).then_some((
      word & 31,
      (word >> 5) & 31,
      ((word >> 10) & 0xFFF) * 8,
   ))
}

/// `stp xT, xT2, [xN, #off]` (64-bit, signed offset): `(T, T2, N, off)`.
pub fn stp_x(word: u32) -> Option<(u32, u32, u32, i32)> {
   ldp_x(word ^ 0x0040_0000).filter(|_| word & 0xFFC0_0000 == 0xA900_0000)
}

/// `b` or `bl` at `text[at]`: `(is_bl, target index)`.
pub fn branch(text: &[u32], at: usize) -> Option<(bool, usize)> {
   let word = *text.get(at)?;
   if word & 0x7C00_0000 != 0x1400_0000 {
      return None;
   }
   let imm = (word & 0x03FF_FFFF) as i64;
   let imm = if imm & (1 << 25) != 0 {
      imm - (1 << 26)
   } else {
      imm
   };
   let to = usize::try_from(at as i64 + imm)
      .ok()
      .filter(|&to| to < text.len())?;
   Some((word & 0x8000_0000 != 0, to))
}

/// A call's callee, through one `b` thunk.
pub fn callee(text: &[u32], at: usize) -> Option<usize> {
   let (true, to) = branch(text, at)? else {
      return None;
   };
   Some(match branch(text, to) {
      Some((false, past)) => past,
      _ => to,
   })
}

/// `sub sp, sp, #imm`.
pub fn is_sub_sp(word: u32) -> bool {
   word & 0xFF80_03FF == 0xD100_03FF
}

/// `stur xT, [xN, #off]`: `(T, N, off)`.
pub fn stur_x(word: u32) -> Option<(u32, u32, i32)> {
   if word & 0xFFE0_0C00 != 0xF800_0000 {
      return None;
   }
   let imm = ((word >> 12) & 0x1FF) as i32;
   let imm = if imm & 0x100 != 0 { imm - 0x200 } else { imm };
   Some((word & 31, (word >> 5) & 31, imm))
}

/// Whether `word` may write `reg`. Errs on the side of yes; a store doesn't, a
/// call writes `x30`.
pub fn writes(word: u32, reg: u32) -> bool {
   if word & 0x0A00_0000 == 0x0800_0000 {
      // Loads and stores: only loads write their registers (writeback aside).
      let load = word & (1 << 22) != 0;
      let pair = word & 0x3A00_0000 == 0x2800_0000;
      return load && (word & 31 == reg || (pair && (word >> 10) & 31 == reg));
   }
   if word & 0x1C00_0000 == 0x1400_0000 {
      // Branches.
      return is_call(word) && reg == 30;
   }
   word & 31 == reg
}

/// The latest instruction in `text[from..to]` that may write `reg`.
pub fn last_write(text: &[u32], from: usize, to: usize, reg: u32) -> Option<usize> {
   (from..to).rev().find(|&i| writes(text[i], reg))
}

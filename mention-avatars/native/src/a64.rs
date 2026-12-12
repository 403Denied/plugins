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

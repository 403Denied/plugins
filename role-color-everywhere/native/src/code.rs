//! Discord's code as the locators read it: its instructions by index, over the
//! index Sunbird built of the running image (see `Api::index`), or of an
//! executable from disk in tests.

use std::{
   borrow::Cow,
   cell::OnceCell,
};

use phoenix_hook::image::{
   Image,
   Segment,
};
use phoenix_sigs::index::{
   Index,
   Isa,
};

use crate::a64::{
   add_imm,
   adrp,
};

/// Discord's `__text` as instruction words, with the index Sunbird built of it.
pub struct Code<'a> {
   pub ix:   &'a Index<'a>,
   image:    &'a Image<'a>,
   /// The instructions, from `text_at`.
   pub text: Cow<'a, [u32]>,
   text_at:  usize,
}

impl<'a> Code<'a> {
   /// `image`'s `__text`.
   pub fn new(ix: &'a Index<'a>, image: &'a Image<'a>) -> Result<Self, String> {
      let section = text(image)?;
      let bytes: &'a [u8] = &section.bytes;
      // SAFETY: `u32` has no invalid bit patterns; `align_to` only hands out
      // the aligned middle.
      let (head, words, _) = unsafe { bytes.align_to::<u32>() };
      let text = if head.is_empty() {
         Cow::Borrowed(words)
      } else {
         Cow::Owned(
            bytes
               .as_chunks::<4>()
               .0
               .iter()
               .map(|&word| u32::from_le_bytes(word))
               .collect(),
         )
      };
      Ok(Self {
         ix,
         image,
         text,
         text_at: section.addr,
      })
   }

   /// The address of instruction `at`.
   pub const fn addr(&self, at: usize) -> usize {
      self.text_at + at * 4
   }

   /// The instruction at `addr`.
   pub fn index_of(&self, addr: usize) -> Option<usize> {
      let at = addr.checked_sub(self.text_at)? / 4;
      (at < self.text.len()).then_some(at)
   }

   /// The function holding instruction `at`, as `(start, end)` instructions.
   pub fn function_of(&self, at: usize) -> Option<(usize, usize)> {
      let func = self.ix.function(self.addr(at))?;
      Some((self.index_of(func.start)?, self.index_of(func.end - 4)? + 1))
   }

   /// Where the pointer at `addr` points, with dyld's fixups (or the file's)
   /// applied.
   pub fn pointer_at(&self, addr: usize) -> Option<usize> {
      self.image.read_usize(addr)
   }

   /// The pointers in Discord's data that point at `target`.
   pub fn pointers_to(&self, target: usize) -> Vec<usize> {
      self.image.pointers_to(target)
   }

   /// The calls and tail jumps to instruction `at`, by index.
   pub fn call_sites(&self, at: usize) -> Vec<usize> {
      self
         .ix
         .call_sites(self.addr(at))
         .into_iter()
         .filter_map(|site| self.index_of(site))
         .collect()
   }

   /// Where `needle` is in Discord's constants.
   pub fn find_bytes(&self, needle: &[u8]) -> Vec<usize> {
      self.ix.text(needle)
   }

   /// The `add`s of the `adrp` + `add` pairs that make any of `targets`, by
   /// index.
   pub fn refs_to(&self, targets: &[usize]) -> Vec<usize> {
      let mut found = Vec::new();
      for &target in targets {
         for (site, _) in self.ix.loads_of(target..target + 1) {
            let Some(at) = self.index_of(site) else {
               continue;
            };
            if let Some(add) = self.add_after(at, target) {
               found.push(add);
            }
         }
      }
      found.sort_unstable();
      found.dedup();
      found
   }

   /// The `add` at or after `at` that finishes making `target`.
   fn add_after(&self, at: usize, target: usize) -> Option<usize> {
      let low = (target & 0xFFF) as u64;
      if let Some((_, _, imm)) = add_imm(self.text[at])
         && imm == low
      {
         return Some(at);
      }
      let (reg, _) = adrp(self.text[at])?;
      (at + 1..(at + 8).min(self.text.len()))
         .find(|&next| add_imm(self.text[next]).is_some_and(|(_, rn, imm)| rn == reg && imm == low))
   }
}

/// The largest executable section of `image`, which on Mach-O is `__text`.
fn text<'a>(image: &'a Image<'a>) -> Result<&'a Segment<'a>, String> {
   image
      .segments
      .iter()
      .filter(|segment| segment.executable)
      .max_by_key(|segment| segment.bytes.len())
      .ok_or_else(|| "Discord has no code".to_owned())
}

/// Discord's code in this process. Sunbird's index of it, which takes seconds
/// to build, is only asked for when a locator isn't saved for this build.
pub struct Running<'a> {
   image:   &'a Image<'a>,
   text_at: usize,
   ix:      OnceCell<Index<'a>>,
}

impl<'a> Running<'a> {
   /// Where an address sits in the code, for logs: the same on every start of
   /// one build.
   pub const fn offset(&self, addr: usize) -> usize {
      addr.wrapping_sub(self.text_at)
   }

   fn index(&self) -> Result<&Index<'a>, String> {
      if let Some(ix) = self.ix.get() {
         return Ok(ix);
      }
      let parts = crate::index_parts().ok_or("Sunbird couldn't index Discord's code")?;
      // SAFETY: Sunbird lent `parts` from its index of this image, and keeps
      // them for the life of the process.
      let ix = unsafe { Index::from_parts(self.image, Isa::HOST, parts) }?;
      Ok(self.ix.get_or_init(|| ix))
   }

   /// `locate`'s result, saved by Sunbird under `name`, which moves its
   /// addresses with the code on a later start.
   pub fn found<T: serde::Serialize + serde::de::DeserializeOwned>(
      &self,
      name: &str,
      locate: impl FnOnce(&Code<'_>) -> Result<T, String>,
   ) -> Result<T, String> {
      crate::cached(name, || locate(&Code::new(self.index()?, self.image)?))
   }
}

/// Runs `f` on Discord's code in this process.
pub fn running<T>(f: impl FnOnce(&Running<'_>) -> Result<T, String>) -> Result<T, String> {
   // SAFETY: Discord's executable stays mapped for the life of the process.
   let images = unsafe { Image::loaded() };
   let exe =
      std::env::current_exe().map_err(|err| format!("Discord's executable has no path: {err}"))?;
   let image = images
      .into_iter()
      .find(|image| std::path::Path::new(&image.path) == exe)
      .ok_or("Discord's executable isn't among the loaded images")?;
   f(&Running {
      image:   &image,
      text_at: text(&image)?.addr,
      ix:      OnceCell::new(),
   })
}

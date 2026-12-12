//! The colors the plugin sends, for the hooks to read on Discord's UI thread.

use std::{
   collections::{
      HashMap,
      HashSet,
   },
   sync::{
      Mutex,
      PoisonError,
      RwLock,
   },
};

/// Role id to `0xRRGGBB`, for every role with a color.
static ROLES: RwLock<Option<HashMap<u64, u32>>> = RwLock::new(None);

/// A snowflake written in decimal.
pub fn parse_id(text: &[u8]) -> Option<u64> {
   if text.is_empty() || text.len() > 20 {
      return None;
   }
   text.iter().try_fold(0u64, |id, &byte| {
      byte.is_ascii_digit().then_some(())?;
      id.checked_mul(10)?.checked_add(u64::from(byte - b'0'))
   })
}

/// `"id:rrggbb,id:rrggbb"`, anything else skipped.
fn parse_table(text: &str) -> HashMap<u64, u32> {
   text
      .split(',')
      .filter_map(|pair| {
         let (id, rgb) = pair.split_once(':')?;
         let rgb = u32::from_str_radix(rgb.trim(), 16)
            .ok()
            .filter(|&rgb| rgb != 0 && rgb <= 0xFF_FFFF)?;
         Some((parse_id(id.trim().as_bytes())?, rgb))
      })
      .collect()
}

pub fn set_roles(text: &str) -> usize {
   let table = parse_table(text);
   let count = table.len();
   *ROLES.write().unwrap_or_else(PoisonError::into_inner) = Some(table);
   count
}

/// `rgb` as Phoenix's `0xRRGGBBAA`, keeping the alpha of the color it replaces.
pub fn rgba(rgb: u32, was: u64) -> u64 {
   u64::from(rgb << 8) | (was & 0xFF)
}

/// Server and user id to `0xRRGGBB`, or 0 for a member with no colored role.
static MEMBERS: RwLock<Option<HashMap<(u64, u64), u32>>> = RwLock::new(None);
/// Members drawn whose color the plugin hasn't sent yet.
static WANTED: Mutex<Option<HashSet<(u64, u64)>>> = Mutex::new(None);

/// The member's color, or `None` while it isn't known; then the plugin is asked
/// for it.
pub fn member(guild: u64, user: u64) -> Option<u32> {
   if let Some(&rgb) = MEMBERS
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .and_then(|map| map.get(&(guild, user)))
   {
      return (rgb != 0).then_some(rgb);
   }
   WANTED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .get_or_insert_default()
      .insert((guild, user));
   None
}

/// `"guild:user,guild:user"`: who the plugin should send colors for, once each.
pub fn take_wanted() -> String {
   let wanted = WANTED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .take()
      .unwrap_or_default();
   wanted
      .iter()
      .map(|(guild, user)| format!("{guild}:{user}"))
      .collect::<Vec<_>>()
      .join(",")
}

/// `"guild:user:rrggbb,..."` (`0` for no color) added to what's known; `reset`
/// forgets the rest first. Returns how many it took.
pub fn set_members(text: &str, reset: bool) -> usize {
   let entries: Vec<_> = text
      .split(',')
      .filter_map(|entry| {
         let mut parts = entry.trim().splitn(3, ':');
         let guild = parse_id(parts.next()?.as_bytes())?;
         let user = parse_id(parts.next()?.as_bytes())?;
         let rgb = u32::from_str_radix(parts.next()?, 16)
            .ok()
            .filter(|&rgb| rgb <= 0xFF_FFFF)?;
         Some(((guild, user), rgb))
      })
      .collect();
   let count = entries.len();
   let mut members = MEMBERS.write().unwrap_or_else(PoisonError::into_inner);
   let map = members.get_or_insert_default();
   if reset {
      map.clear();
   }
   map.extend(entries);
   count
}

pub fn role(id: u64) -> Option<u32> {
   ROLES
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()?
      .get(&id)
      .copied()
}

/// Gradient roles: the primary color, `0xRRGGBB`, and the gradient's colors
/// from it.
static GRADIENTS: RwLock<Vec<(u32, Vec<u32>)>> = RwLock::new(Vec::new());
static ANY_GRADIENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `"rrggbb:rrggbb[:rrggbb],..."`: each gradient role's colors, primary first,
/// replacing the last table. Returns how many it took.
pub fn set_gradients(text: &str) -> usize {
   let mut table: Vec<(u32, Vec<u32>)> = text
      .split(',')
      .filter_map(|entry| {
         let stops = entry
            .trim()
            .split(':')
            .map(|rgb| {
               u32::from_str_radix(rgb, 16)
                  .ok()
                  .filter(|&rgb| rgb <= 0xFF_FFFF)
            })
            .collect::<Option<Vec<_>>>()?;
         (stops.len() >= 2 && stops[0] != 0).then(|| (stops[0], stops))
      })
      .collect();
   table.dedup_by_key(|(primary, _)| *primary);
   let count = table.len();
   ANY_GRADIENT.store(count > 0, std::sync::atomic::Ordering::Release);
   *GRADIENTS.write().unwrap_or_else(PoisonError::into_inner) = table;
   count
}

pub fn gradient_count() -> usize {
   GRADIENTS
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .len()
}

pub fn has_gradients() -> bool {
   ANY_GRADIENT.load(std::sync::atomic::Ordering::Acquire)
}

/// Whether two colors are the same but for rounding.
fn near(a: u32, b: u32) -> bool {
   [16, 8, 0]
      .iter()
      .all(|&at| ((a >> at) & 0xFF).abs_diff((b >> at) & 0xFF) <= 1)
}

/// The gradient that text in `color` (an `Hsla`) takes, if its color is a
/// gradient role's.
pub fn gradient(color: [f32; 4]) -> Option<Vec<u32>> {
   let [h, s, l, a] = color;
   if !(a > 0.0 && (0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&l)) {
      return None;
   }
   let rgb = crate::gradient::rgb([h, s, l]);
   let table = GRADIENTS.read().unwrap_or_else(PoisonError::into_inner);
   table
      .iter()
      .find(|(primary, _)| near(*primary, rgb))
      .map(|(_, stops)| stops.clone())
}

/// Whether any of the runs' colors starts a gradient.
pub fn any_gradient(runs: &[(u32, [f32; 4])]) -> bool {
   runs.iter().any(|&(_, color)| gradient(color).is_some())
}

/// Held by tests that use the shared tables.
#[cfg(test)]
pub(crate) static SERIAL: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn reads_ids_and_tables() {
      assert_eq!(
         parse_id(b"1234567890123456789"),
         Some(1_234_567_890_123_456_789)
      );
      assert_eq!(parse_id(b"online"), None);
      assert_eq!(parse_id(b""), None);
      assert_eq!(parse_id(b"99999999999999999999"), None);
      let table = parse_table("12:ff0000, 34:00ff00,56:000000,bad,78:zz,90:1000000");
      assert_eq!(table.len(), 2);
      assert_eq!(table[&12], 0xFF_0000);
      assert_eq!(table[&34], 0x00_FF00);
   }

   #[test]
   fn asks_for_members_once_and_remembers_them() {
      let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
      take_wanted();
      assert_eq!(member(1, 2), None);
      assert_eq!(member(1, 2), None);
      assert_eq!(take_wanted(), "1:2");
      assert_eq!(take_wanted(), "");
      assert_eq!(set_members("1:2:ff00ff,1:3:0,bad", false), 2);
      assert_eq!(member(1, 2), Some(0xFF_00FF));
      assert_eq!(member(1, 3), None);
      assert_eq!(take_wanted(), "");
      assert_eq!(rgba(0x12_3456, 0xAABB_CC80), 0x1234_5680);
   }
}

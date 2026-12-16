use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
   },
};

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   entities::Message,
   host::{
      defer,
      now,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   stores::{
      Cell,
      Rows,
      sql,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Align,
      Button,
      ButtonStyle,
      Choice,
      Component,
      Decorator,
      Dialog,
      DialogSize,
      MessageAction,
      Mounted,
      Node,
      Piece,
      Rendered,
      Scroll,
      Space,
      Stack,
      Text,
      TextStyle,
      add_message_action,
      add_profile_section,
      copy,
      current_place,
      open_dialog,
      toast,
   },
};

const PAGE_TAG: u32 = 0;
const COPY: u32 = 1;
const SECTION_TAG: u32 = 2;
const CLOSE: u32 = 3;
/// Role list rows are tagged `ROLE + View::of_pick` number.
const ROLE: u32 = 16;
/// Info buttons are tagged `INFO + ` their row's index.
const INFO: u32 = 1 << 16;
// Discord's own permission editor marks, as Vencord's viewer draws them.
// Desktop tints an SVG with its fill, and phones show it as an image.
const ALLOWED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path fill="#23a55a" d="M8.99991 16.17L4.82991 12L3.40991 13.41L8.99991 19L20.9999 7.00003L19.5899 5.59003L8.99991 16.17Z"/></svg>"##;
const DENIED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path fill="#f23f43" d="M18.4 4L12 10.4L5.6 4L4 5.6L10.4 12L4 18.4L5.6 20L12 13.6L18.4 20L20 18.4L13.6 12L20 5.6L18.4 4Z"/></svg>"##;

const EVERYONE: &str = "@everyone";
const ADMINISTRATOR: u32 = 3;
const VIEW_CHANNEL: u32 = 10;
const READ_MESSAGE_HISTORY: u32 = 16;
const THREADS: [u32; 3] = [10, 11, 12];

const GROUPS: [(&str, &[(u32, &str)]); 3] = [
   ("General", &[
      (10, "View Channels"),
      (4, "Manage Channels"),
      (28, "Manage Roles"),
      (43, "Create Expressions"),
      (30, "Manage Expressions"),
      (7, "View Audit Log"),
      (19, "View Server Insights"),
      (41, "View Server Subscription Insights"),
      (29, "Manage Webhooks"),
      (5, "Manage Server"),
      (0, "Create Invite"),
      (26, "Change Nickname"),
      (27, "Manage Nicknames"),
      (1, "Kick Members"),
      (2, "Ban Members"),
      (40, "Timeout Members"),
      (44, "Create Events"),
      (33, "Manage Events"),
      (3, "Administrator"),
   ]),
   ("Text", &[
      (11, "Send Messages"),
      (38, "Send Messages in Threads"),
      (35, "Create Public Threads"),
      (36, "Create Private Threads"),
      (14, "Embed Links"),
      (15, "Attach Files"),
      (6, "Add Reactions"),
      (18, "Use External Emoji"),
      (37, "Use External Stickers"),
      (17, "Mention @everyone, @here, and All Roles"),
      (13, "Manage Messages"),
      (51, "Pin Messages"),
      (52, "Bypass Slowmode"),
      (34, "Manage Threads"),
      (16, "Read Message History"),
      (12, "Send Text-to-Speech Messages"),
      (46, "Send Voice Messages"),
      (49, "Create Polls"),
      (31, "Use Application Commands"),
      (50, "Use External Apps"),
   ]),
   ("Voice", &[
      (20, "Connect"),
      (21, "Speak"),
      (9, "Video"),
      (39, "Use Activities"),
      (42, "Use Soundboard"),
      (45, "Use External Sounds"),
      (25, "Use Voice Activity"),
      (8, "Priority Speaker"),
      (22, "Mute Members"),
      (23, "Deafen Members"),
      (24, "Move Members"),
      (48, "Set Voice Channel Status"),
      (32, "Request to Speak"),
   ]),
];

fn name_of(bit: u32) -> Option<&'static str> {
   GROUPS
      .iter()
      .flat_map(|(_, perms)| perms.iter())
      .find(|(key, _)| *key == bit)
      .map(|(_, name)| *name)
}

#[derive(Clone, Default)]
struct Role {
   id:          u64,
   name:        String,
   position:    u32,
   permissions: u64,
}

#[derive(Default)]
struct Granted {
   value:  u64,
   source: HashMap<u32, String>,
   denied: HashMap<u32, String>,
}

#[derive(Default)]
struct Permissions {
   roles:     Vec<Role>,
   everyone:  u64,
   all:       Option<String>,
   server:    Granted,
   channel:   Option<Granted>,
   timed_out: bool,
}

#[derive(Default, sunbird_sdk::FromJson)]
struct Channel {
   name:      Option<String>,
   r#type:    Option<u32>,
   parent_id: Option<u64>,
}

#[derive(Clone, Default)]
struct Author {
   id:          u64,
   username:    String,
   global_name: Option<String>,
}

fn bits_of(value: u64) -> Vec<u32> {
   (0..64).filter(|bit| value & (1 << bit) != 0).collect()
}

fn known(value: u64) -> Vec<u32> {
   bits_of(value)
      .into_iter()
      .filter(|bit| name_of(*bit).is_some())
      .collect()
}

fn parse_cell_text(rows: &Rows, column: &str) -> Option<String> {
   let index = rows.columns.iter().position(|name| name == column)?;
   let cell = rows.rows.first()?.get(index)?;
   match cell {
      Cell::Text(text) => Some(text.clone()),
      Cell::Blob(bytes) => String::from_utf8(bytes.clone()).ok(),
      Cell::Integer(value) => Some(value.to_string()),
      Cell::Real(value) => Some(value.to_string()),
      _ => None,
   }
}

async fn row_value(table: &str, key: &str) -> Result<Option<Value>, String> {
   let rows = sql(
      format!("SELECT CAST(v AS TEXT) AS v FROM {table} WHERE k = ? LIMIT 1"),
      vec![key.to_owned()],
   )
   .await?;
   let Some(text) = parse_cell_text(&rows, "v") else {
      return Ok(None);
   };
   Ok(Some(Value::parse(&text).ok_or("a store row is not JSON")?))
}

fn big(value: &Value) -> u64 {
   value.unsigned().unwrap_or(0)
}

fn big_optional(value: Option<Value>) -> u64 {
   value.as_ref().map(big).unwrap_or(0)
}

fn unpad(key: &str) -> u64 {
   key.trim_start_matches('0').parse().unwrap_or(0)
}

fn pad(id: u64) -> String {
   format!("{id:020}")
}

fn iso_millis(text: &str) -> Option<u64> {
   if text.len() < 19 {
      return None;
   }
   let year: i64 = text.get(0..4)?.parse().ok()?;
   let month: i64 = text.get(5..7)?.parse().ok()?;
   let day: i64 = text.get(8..10)?.parse().ok()?;
   let hour: i64 = text.get(11..13)?.parse().ok()?;
   let minute: i64 = text.get(14..16)?.parse().ok()?;
   let second: i64 = text.get(17..19)?.parse().ok()?;
   let millis = text.get(19..).and_then(|rest| rest.strip_prefix('.')).map_or(0, |fraction| {
      fraction
         .bytes()
         .take_while(u8::is_ascii_digit)
         .chain(std::iter::repeat(b'0'))
         .take(3)
         .fold(0, |value, digit| value * 10 + i64::from(digit - b'0'))
   });
   let offset: i64 = if matches!(text.chars().last(), Some('Z' | 'z')) {
      0
   } else if let Some(pos) = text.rfind(['+', '-']).filter(|pos| *pos > 10) {
      let sign: i64 = if text.as_bytes()[pos] == b'-' { -1 } else { 1 };
      let hours: i64 = text.get(pos + 1..pos + 3)?.parse().ok()?;
      let minutes: i64 = text.get(pos + 4..pos + 6)?.parse().ok()?;
      sign * (hours * 3600 + minutes * 60)
   } else {
      0
   };
   let days = unix_days(year, month, day)?;
   let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset;
   u64::try_from(seconds * 1000 + millis).ok()
}

fn unix_days(year: i64, month: i64, day: i64) -> Option<i64> {
   if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
      return None;
   }
   let shift = (14 - month) / 12;
   let years = year + 4800 - shift;
   let months = month + 12 * shift - 3;
   let julian =
      day + (153 * months + 2) / 5 + 365 * years + years / 4 - years / 100 + years / 400 - 32045;
   Some(julian - 2_440_588)
}

fn compute(
   guild_id: u64,
   user_id: u64,
   guild: &Value,
   member: &Value,
   overwrites: Option<&[Value]>,
   now_ms: u64,
) -> Permissions {
   let list = match guild.get("roles") {
      Some(value) if value.kind() == sunbird::plugin::json::Kind::Array => value.items(),
      Some(value) if value.kind() == sunbird::plugin::json::Kind::Object => {
         value
            .entries()
            .into_iter()
            .map(|(_, value)| value)
            .collect()
      },
      _ => Vec::new(),
   };
   let all_roles: Vec<Role> = list
      .iter()
      .filter_map(|item| {
         let id = big(&item.get("id")?);
         let permissions = big(&item.get("permissions")?);
         let name = item
            .get("name")
            .and_then(|value| value.text())
            .unwrap_or_default();
         let position = item
            .get("position")
            .and_then(|value| value.unsigned())
            .unwrap_or(0) as u32;
         Some(Role {
            id,
            name,
            position,
            permissions,
         })
      })
      .collect();

   let everyone = all_roles.iter().find(|role| role.id == guild_id).cloned();

   let member_role_ids: HashSet<u64> = member
      .get("roles")
      .filter(|roles| roles.kind() == sunbird::plugin::json::Kind::Array)
      .map(|roles| roles.items().iter().map(big).collect())
      .unwrap_or_default();

   let mut roles: Vec<Role> = member_role_ids
      .into_iter()
      .filter(|id| *id != guild_id)
      .filter_map(|id| all_roles.iter().find(|role| role.id == id).cloned())
      .collect();
   roles.sort_by_key(|role| std::cmp::Reverse(role.position));

   let mut server = Granted::default();
   if let Some(everyone) = &everyone {
      for bit in bits_of(everyone.permissions & !server.value) {
         server.source.insert(bit, EVERYONE.to_owned());
      }
      server.value |= everyone.permissions;
   }
   for role in &roles {
      for bit in bits_of(role.permissions & !server.value) {
         server.source.insert(bit, role.name.clone());
      }
      server.value |= role.permissions;
   }

   let owner_id = guild
      .get("properties")
      .and_then(|properties| properties.get("owner_id"))
      .or_else(|| guild.get("owner_id"))
      .map(|owner| big(&owner))
      .filter(|owner| *owner != 0);

   let mut all = None;
   if owner_id == Some(user_id) {
      all = Some("Server owner".to_owned());
   } else if server.value & (1 << ADMINISTRATOR) != 0 {
      let source = server
         .source
         .get(&ADMINISTRATOR)
         .cloned()
         .unwrap_or_else(|| EVERYONE.to_owned());
      all = Some(format!("Administrator (via {source})"));
   }

   let timed_out = member
      .get("communication_disabled_until")
      .and_then(|until| until.text())
      .and_then(|until| iso_millis(&until))
      .is_some_and(|until| until > now_ms);

   if let Some(all) = all {
      return Permissions {
         roles,
         everyone: everyone.map_or(0, |role| role.permissions),
         all: Some(all),
         server,
         channel: None,
         timed_out: false,
      };
   }

   let mut channel = overwrites.map(|overwrites| {
      let mut out = Granted {
         value:  server.value,
         source: server.source.clone(),
         denied: HashMap::new(),
      };
      let step = |out: &mut Granted, allow: u64, deny: u64, label: &dyn Fn(u32) -> String| {
         let before = out.value;
         let after = (before & !deny) | allow;
         for bit in bits_of(before & !after) {
            out.denied.insert(bit, label(bit));
            out.source.remove(&bit);
         }
         for bit in bits_of(after & !before) {
            out.source.insert(bit, label(bit));
            out.denied.remove(&bit);
         }
         out.value = after;
      };

      if let Some(everyone) = overwrites
         .iter()
         .find(|o| big_optional(o.get("id")) == guild_id)
      {
         let allow = big_optional(everyone.get("allow"));
         let deny = big_optional(everyone.get("deny"));
         step(&mut out, allow, deny, &|_| {
            format!("overwrite for {EVERYONE}")
         });
      }

      let mut allow = 0;
      let mut deny = 0;
      let mut allowed_by = HashMap::new();
      let mut denied_by = HashMap::new();
      for role in &roles {
         if let Some(o) = overwrites.iter().find(|o| {
            o.get("type").and_then(|ty| ty.unsigned()) == Some(0)
               && big_optional(o.get("id")) == role.id
         }) {
            let role_allow = big_optional(o.get("allow"));
            let role_deny = big_optional(o.get("deny"));
            for bit in bits_of(role_allow) {
               allowed_by.entry(bit).or_insert_with(|| role.name.clone());
            }
            for bit in bits_of(role_deny) {
               denied_by.entry(bit).or_insert_with(|| role.name.clone());
            }
            allow |= role_allow;
            deny |= role_deny;
         }
      }
      step(&mut out, allow, deny, &|bit| {
         format!(
            "overwrite for {}",
            allowed_by
               .get(&bit)
               .cloned()
               .or_else(|| denied_by.get(&bit).cloned())
               .unwrap_or_else(|| EVERYONE.to_owned())
         )
      });

      if let Some(member_overwrite) = overwrites.iter().find(|o| {
         o.get("type").and_then(|ty| ty.unsigned()) == Some(1)
            && big_optional(o.get("id")) == user_id
      }) {
         step(
            &mut out,
            big_optional(member_overwrite.get("allow")),
            big_optional(member_overwrite.get("deny")),
            &|_| "overwrite for this member".to_owned(),
         );
      }

      if out.value & (1 << VIEW_CHANNEL) == 0 {
         return Granted {
            value:  0,
            source: HashMap::new(),
            denied: HashMap::from([(
               VIEW_CHANNEL,
               out.denied
                  .get(&VIEW_CHANNEL)
                  .cloned()
                  .unwrap_or_else(|| "not granted".to_owned()),
            )]),
         };
      }
      out
   });

   if timed_out {
      timeout(&mut server);
      if let Some(channel) = channel.as_mut() {
         timeout(channel);
      }
   }
   Permissions {
      roles,
      everyone: everyone.map_or(0, |role| role.permissions),
      all,
      server,
      channel,
      timed_out,
   }
}

fn timeout(granted: &mut Granted) {
   granted.value &= (1 << VIEW_CHANNEL) | (1 << READ_MESSAGE_HISTORY);
   granted
      .source
      .retain(|bit, _| granted.value & (1 << bit) != 0);
}

/// What the page lists: everything the member ends up with, or what one of
/// their roles grants by itself (`roles[n]`, and `@everyone` past the end).
#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
   All,
   Role(usize),
}

impl View {
   const fn of_pick(pick: usize) -> Self {
      match pick {
         0 => Self::All,
         pick => Self::Role(pick - 1),
      }
   }
}

/// One permission on the page.
struct Line {
   name:   &'static str,
   on:     bool,
   detail: String,
}

fn role_name(permissions: &Permissions, index: usize) -> &str {
   permissions
      .roles
      .get(index)
      .map_or(EVERYONE, |role| role.name.as_str())
}

fn lines(permissions: &Permissions, view: View) -> Vec<(&'static str, Vec<Line>)> {
   GROUPS
      .iter()
      .map(|(group, perms)| {
         let lines = perms
            .iter()
            .map(|&(bit, name)| {
               let has = |value: u64| value & (1 << bit) != 0;
               let (on, detail) = match (view, &permissions.all, &permissions.channel) {
                  (View::Role(index), ..) => {
                     let value = permissions
                        .roles
                        .get(index)
                        .map_or(permissions.everyone, |role| role.permissions);
                     (has(value), String::new())
                  },
                  (View::All, Some(all), _) => (true, all.clone()),
                  (View::All, None, Some(channel)) if !has(channel.value) => {
                     let why = channel.denied.get(&bit);
                     (
                        false,
                        why.map(|why| format!("denied by {why}"))
                           .unwrap_or_default(),
                     )
                  },
                  (View::All, None, granted) => {
                     let granted = granted.as_ref().unwrap_or(&permissions.server);
                     let source = granted.source.get(&bit);
                     (
                        has(granted.value),
                        source
                           .map(|source| format!("from {source}"))
                           .unwrap_or_default(),
                     )
                  },
               };
               Line { name, on, detail }
            })
            .collect();
         (*group, lines)
      })
      .collect()
}

fn subtitle(permissions: &Permissions, view: View, channel: &str) -> String {
   match (view, &permissions.all) {
      (View::Role(index), _) => {
         format!(
            "What {} grants on the server",
            role_name(permissions, index)
         )
      },
      (View::All, Some(all)) => format!("{all}, so every permission"),
      (View::All, None) if permissions.timed_out => {
         "Timed out, so only View Channels and Read Message History apply".to_owned()
      },
      (View::All, None) if permissions.channel.is_some() => {
         format!("What they can do in #{channel}")
      },
      (View::All, None) => "What they can do on the server".to_owned(),
   }
}

fn copy_text(title: &str, permissions: &Permissions, channel: &str) -> String {
   let roles = std::iter::once(EVERYONE)
      .chain(permissions.roles.iter().map(|role| role.name.as_str()))
      .collect::<Vec<_>>()
      .join(", ");
   let mut text = format!(
      "{title}\nRoles: {roles}\n{}",
      subtitle(permissions, View::All, channel)
   );
   for (group, lines) in lines(permissions, View::All) {
      text.push_str(&format!("\n\n{group}"));
      for line in lines {
         let mark = if line.on { '✓' } else { '✗' };
         text.push_str(&format!("\n{mark} {}", line.name));
         if !line.detail.is_empty() {
            text.push_str(&format!(" ({})", line.detail));
         }
      }
   }
   text
}

fn pick_label(permissions: &Permissions, pick: usize) -> String {
   match View::of_pick(pick) {
      View::All => "All permissions".to_owned(),
      View::Role(index) => role_name(permissions, index).to_owned(),
   }
}

/// A row of the role list, Discord's sidebar style.
fn role_row(label: &str, active: bool) -> Component {
   Component::Button(Button {
      label: label.to_owned(),
      icon: None,
      style: ButtonStyle::Ghost,
      active,
      disabled: false,
   })
}

fn colored(value: &str, style: TextStyle, color: Option<u32>) -> Result<Node, String> {
   Node::create(
      0,
      &Component::Text(Text {
         value: value.to_owned(),
         style,
         color,
      }),
   )
   .map_err(|err| err.name().to_owned())
}

/// A column, which takes the row's width left over by its siblings.
fn cell(content: &Node) -> Result<Node, String> {
   let cell = Node::create(0, &Component::Column(stack(Space::None, Align::Start)))
      .map_err(|err| err.name().to_owned())?;
   cell.insert(content, None);
   Ok(cell)
}

/// The list for `view`: each group's name, then a row per permission with a
/// red cross or green check and an info button (tagged `INFO + n`) saying
/// why, and the text each info button shows.
fn list_rows(permissions: &Permissions, view: View) -> Result<(Vec<Node>, Vec<String>), String> {
   let fail = |err: sunbird::plugin::ui::UiError| err.name().to_owned();
   let mut nodes = Vec::new();
   let mut details = Vec::new();
   for (group, lines) in lines(permissions, view) {
      nodes.push(colored(group, TextStyle::Label, None)?);
      for line in lines {
         let row =
            Node::create(0, &Component::Row(stack(Space::Md, Align::Center))).map_err(fail)?;
         let mark = if line.on { ALLOWED } else { DENIED };
         let mark = Node::create(0, &Component::Icon(Icon::Svg(mark.to_owned()))).map_err(fail)?;
         row.insert(&mark, None);
         row.insert(&cell(&colored(line.name, TextStyle::Body, None)?)?, None);
         let tag = INFO + u32::try_from(details.len()).map_err(|err| err.to_string())?;
         let info = Node::create(
            tag,
            &Component::Button(Button {
               label:    "Why".to_owned(),
               icon:     Some(Icon::Mana("CircleInformation".to_owned())),
               style:    ButtonStyle::Icon,
               active:   false,
               disabled: false,
            }),
         )
         .map_err(fail)?;
         row.insert(&info, None);
         nodes.push(row);
         nodes.push(Node::create(0, &Component::Divider).map_err(fail)?);
         let state = if line.on { "Allowed" } else { "Denied" };
         details.push(if line.detail.is_empty() {
            format!("{}: {state}", line.name)
         } else {
            format!("{}: {state}, {}", line.name, line.detail)
         });
      }
   }
   Ok((nodes, details))
}

struct Page {
   _mounted: Mounted,
   shown:    Option<Shown>,
}

/// The parts of a permissions dialog that change with the role picked.
struct Shown {
   permissions: Permissions,
   channel:     String,
   copy:        String,
   view:        View,
   roles:       Vec<Node>,
   heading:     Node,
   list:        Node,
   rows:        Vec<Node>,
   details:     Vec<String>,
}

impl Shown {
   fn pick(&mut self, pick: usize) -> Result<(), String> {
      let fail = |err: sunbird::plugin::ui::UiError| err.name().to_owned();
      let view = View::of_pick(pick);
      if view == self.view || pick >= self.roles.len() {
         return Ok(());
      }
      let (rows, details) = list_rows(&self.permissions, view)?;
      for (at, role) in self.roles.iter().enumerate() {
         role
            .update(&role_row(&pick_label(&self.permissions, at), at == pick))
            .map_err(fail)?;
      }
      self
         .heading
         .update(&Component::Text(Text {
            value: subtitle(&self.permissions, view, &self.channel),
            style: TextStyle::Muted,
            color: None,
         }))
         .map_err(fail)?;
      for row in self.rows.drain(..) {
         self.list.remove(&row);
      }
      for row in &rows {
         self.list.insert(row, None);
      }
      self.rows = rows;
      self.details = details;
      self.view = view;
      Ok(())
   }
}

const SUMMARY_TTL_MS: u64 = 30_000;
const SUMMARY_LIMIT: usize = 256;

thread_local! {
   static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
   static ACTION: RefCell<Option<sunbird::plugin::ui::Action>> = const { RefCell::new(None) };
   static SECTION: RefCell<Option<Decorator>> = const { RefCell::new(None) };
   static SUMMARY: RefCell<HashMap<(u64, u64), (String, u64)>> = RefCell::new(HashMap::new());
   static PENDING: RefCell<HashSet<(u64, u64)>> = RefCell::new(HashSet::new());
}

fn stack(gap: Space, align: Align) -> Stack {
   Stack {
      gap,
      align,
      wrap: false,
   }
}

/// Opens Discord's dialog for `permissions`: the member's roles listed on
/// the left (every role together first), and what the pick allows on the
/// right.
fn open(title: &str, channel: &str, permissions: Permissions) -> Result<(), String> {
   let fail = |err: sunbird::plugin::ui::UiError| err.name().to_owned();
   let root =
      Node::create(PAGE_TAG, &Component::Row(stack(Space::Lg, Align::Start))).map_err(fail)?;
   let side =
      Node::create(0, &Component::Column(stack(Space::Xs, Align::Stretch))).map_err(fail)?;
   let mut roles = Vec::new();
   for pick in 0..=permissions.roles.len() + 1 {
      let tag = ROLE + u32::try_from(pick).map_err(|err| err.to_string())?;
      let role =
         Node::create(tag, &role_row(&pick_label(&permissions, pick), pick == 0)).map_err(fail)?;
      side.insert(&role, None);
      roles.push(role);
   }
   // A row around the list keeps it as wide as its longest role.
   let left = Node::create(0, &Component::Row(stack(Space::None, Align::Start))).map_err(fail)?;
   left.insert(&side, None);
   root.insert(&left, None);
   let right =
      Node::create(0, &Component::Column(stack(Space::Sm, Align::Stretch))).map_err(fail)?;
   let heading = colored(
      &subtitle(&permissions, View::All, channel),
      TextStyle::Muted,
      None,
   )?;
   right.insert(&heading, None);
   let list = Node::create(
      0,
      &Component::Scroll(Scroll {
         max_height: Some(460),
         columns:    1,
      }),
   )
   .map_err(fail)?;
   let (rows, details) = list_rows(&permissions, View::All)?;
   for row in &rows {
      list.insert(row, None);
   }
   right.insert(&list, None);
   root.insert(&right, None);
   let mounted = dialog(title, None, &root, true)?;
   PAGE.set(Some(Page {
      _mounted: mounted,
      shown:    Some(Shown {
         copy: copy_text(title, &permissions, channel),
         permissions,
         channel: channel.to_owned(),
         view: View::All,
         roles,
         heading,
         list,
         rows,
         details,
      }),
   }));
   Ok(())
}

/// `root` in Discord's dialog, with Copy (when there is something to copy)
/// and Close in its footer.
fn dialog(
   title: &str,
   subtitle: Option<String>,
   root: &Node,
   copyable: bool,
) -> Result<Mounted, String> {
   let fail = |err: sunbird::plugin::ui::UiError| err.name().to_owned();
   let footer = Node::create(0, &Component::Row(stack(Space::Sm, Align::Center))).map_err(fail)?;
   let buttons = [
      (COPY, "Copy", ButtonStyle::Secondary),
      (CLOSE, "Close", ButtonStyle::Primary),
   ];
   for (tag, label, style) in buttons
      .into_iter()
      .filter(|(tag, ..)| copyable || *tag != COPY)
   {
      let button = Node::create(
         tag,
         &Component::Button(Button {
            label: label.to_owned(),
            icon: None,
            style,
            active: false,
            disabled: false,
         }),
      )
      .map_err(fail)?;
      footer.insert(&button, None);
   }
   open_dialog(
      &Dialog {
         title: title.to_owned(),
         subtitle,
         size: DialogSize::Large,
      },
      root,
      Some(&footer),
   )
   .map_err(fail)
}

/// Opens a dialog saying why the permissions couldn't be read.
fn open_error(title: &str, reason: &str) -> Result<(), String> {
   let root = Node::create(
      PAGE_TAG,
      &Component::Column(stack(Space::Md, Align::Stretch)),
   )
   .map_err(|err| err.name().to_owned())?;
   root.insert(&colored(reason, TextStyle::Body, None)?, None);
   let mounted = dialog(title, None, &root, false)?;
   PAGE.set(Some(Page {
      _mounted: mounted,
      shown:    None,
   }));
   Ok(())
}

fn author_name(author: &Author) -> String {
   author
      .global_name
      .clone()
      .unwrap_or_else(|| author.username.clone())
}

async fn cached_author(message_id: u64) -> Option<Author> {
   let rows = sql(
      "SELECT json_extract(CAST(v AS TEXT), '$.author') AS a FROM messages WHERE k LIKE ? LIMIT 1"
         .to_owned(),
      vec![format!("%:{}", pad(message_id))],
   )
   .await
   .ok()?;
   let text = parse_cell_text(&rows, "a")?;
   let value = Value::parse(&text)?;
   let id = big(&value.get("id")?);
   if id == 0 {
      return None;
   }
   Some(Author {
      id,
      username: value
         .get("username")
         .and_then(|value| value.text())
         .unwrap_or_default(),
      global_name: value.get("global_name").and_then(|value| value.text()),
   })
}

async fn load(channel_id: u64, user_id: u64, now_ms: u64) -> Result<Loaded, String> {
   let rows = sql(
      "SELECT k, CAST(v AS TEXT) AS v FROM channels WHERE k LIKE ? LIMIT 1".to_owned(),
      vec![format!("%:{}", pad(channel_id))],
   )
   .await?;
   let key = parse_cell_text(&rows, "k").ok_or("This channel is not in Phoenix's cache.")?;
   let guild_id = unpad(key.split(':').next().unwrap_or(""));
   if guild_id == 0 {
      return Err("Permissions only exist in servers.".to_owned());
   }
   let channel_raw = parse_cell_text(&rows, "v").unwrap_or_default();
   let parsed = Channel::parse(&channel_raw).ok_or("channel is not JSON")?;
   let channel_value = Channel {
      parent_id: parsed.parent_id.filter(|parent| *parent != 0),
      ..parsed
   };

   let guild = row_value("guilds", &pad(guild_id))
      .await?
      .ok_or("This server is not in Phoenix's cache.")?;
   let member = row_value("members", &format!("{}:{}", pad(guild_id), pad(user_id)))
      .await?
      .ok_or(
         "This member is not in Phoenix's cache yet. Open the member list or their profile first.",
      )?;

   let source = if THREADS.contains(&channel_value.r#type.unwrap_or(0)) {
      channel_value.parent_id.unwrap_or(channel_id)
   } else {
      channel_id
   };

   let key = format!("{}:{}", pad(guild_id), pad(source));
   let row = if source == channel_id {
      Value::parse(&channel_raw)
   } else {
      row_value("channels", &key).await?
   };
   // Caches from 2.0.101321 have no `channel_overwrites` table and keep them
   // in the channel's row; the table is for caches that still have one.
   let overwrites = match row.and_then(|row| row.get("permission_overwrites")) {
      Some(overwrites) => Some(overwrites),
      None => row_value("channel_overwrites", &key).await.ok().flatten(),
   }
   .filter(|value| value.kind() == sunbird::plugin::json::Kind::Array)
   .map(|value| value.items())
   .unwrap_or_default();

   let permissions = compute(
      guild_id,
      user_id,
      &guild,
      &member,
      Some(&overwrites),
      now_ms,
   );

   Ok(Loaded {
      channel: channel_value,
      member,
      permissions,
   })
}

struct Loaded {
   channel:     Channel,
   member:      Value,
   permissions: Permissions,
}

fn member_name(member: &Value, author: &Author) -> String {
   member
      .get("nick")
      .and_then(|nick| nick.text())
      .filter(|nick| !nick.is_empty())
      .or_else(|| author.global_name.clone().filter(|name| !name.is_empty()))
      .unwrap_or_else(|| author.username.clone())
}

fn profile_text(permissions: &Permissions) -> String {
   let names: Vec<&str> = permissions
      .roles
      .iter()
      .map(|role| role.name.as_str())
      .collect();
   let shown = if names.is_empty() {
      EVERYONE.to_owned()
   } else {
      let shown = names[..names.len().min(3)].join(" · ");
      if names.len() > 3 {
         format!("{shown} · +{}", names.len() - 3)
      } else {
         shown
      }
   };
   match &permissions.all {
      Some(all) => format!("{shown} · {all}"),
      None => {
         format!(
            "{shown} · {} permissions",
            known(permissions.server.value).len()
         )
      },
   }
}

struct PermissionsViewer;

#[sunbird_sdk::plugin(
   grants: [gateway],
   description: "Shows someone's roles and permissions on a server and in a channel",
   version: "1.0.3",
   author: "yuax",
)]
impl Plugin for PermissionsViewer {
   async fn init() -> Result<(), String> {
      let action = add_message_action(PAGE_TAG, &MessageAction {
         row:         Choice {
            label:  "View Permissions".to_owned(),
            icon:   Some(Icon::Mana("PaperLock".to_owned())),
            danger: false,
         },
         priority:    0,
         conditional: false,
         children:    vec![],
      })
      .map_err(|err| err.name())?;
      ACTION.set(Some(action));
      let section = add_profile_section(SECTION_TAG, "Permissions", 0).map_err(|err| err.name())?;
      SECTION.set(Some(section));
      Ok(())
   }

   async fn ui_event(tag: u32, event: Event, _place: Place) {
      match (tag, event) {
         (CLOSE, Event::Press) | (PAGE_TAG, Event::Dismissed) => {
            PAGE.take();
         },
         (COPY, Event::Press) => {
            PAGE.with_borrow(|page| {
               if let Some(shown) = page.as_ref().and_then(|page| page.shown.as_ref()) {
                  copy(&shown.copy);
                  toast("Copied permissions");
               }
            });
         },
         (INFO.., Event::Press) => {
            PAGE.with_borrow(|page| {
               if let Some(shown) = page.as_ref().and_then(|page| page.shown.as_ref())
                  && let Some(detail) = shown.details.get((tag - INFO) as usize)
               {
                  toast(detail);
               }
            });
         },
         (ROLE.., Event::Press) => {
            PAGE.with_borrow_mut(|page| {
               if let Some(shown) = page.as_mut().and_then(|page| page.shown.as_mut())
                  && let Err(err) = shown.pick((tag - ROLE) as usize)
               {
                  write(Level::Warn, &format!("permissions-viewer: {err}"));
               }
            });
         },
         _ => {},
      }
   }

   async fn message_action(_tag: u32, _child: Option<u32>, message: &Message) {
      let Some(channel_id) = current_place().channel else {
         toast("This message is not cached");
         return;
      };
      let author = match message.author() {
         Some(author) => {
            let username = author.username().unwrap_or_default();
            let global_name = message
               .json()
               .get("author")
               .and_then(|author| author.get("global_name"))
               .and_then(|global_name| global_name.text());
            Some(Author {
               id: author.id().unwrap_or(0),
               username,
               global_name,
            })
            .filter(|author| author.id != 0)
         },
         None => None,
      };
      let author = match author {
         Some(author) => author,
         None => {
            match message.id() {
               Some(id) => {
                  match cached_author(id).await {
                     Some(author) => author,
                     None => {
                        toast("This message is not cached");
                        return;
                     },
                  }
               },
               None => {
                  toast("This message is not cached");
                  return;
               },
            }
         },
      };

      match load(channel_id, author.id, now()).await {
         Ok(loaded) => {
            let name = member_name(&loaded.member, &author);
            let title = format!("{name} Permissions");
            let channel = loaded.channel.name.as_deref().unwrap_or("channel");
            if let Err(err) = open(&title, channel, loaded.permissions) {
               write(
                  Level::Warn,
                  &format!("permissions-viewer: open page failed: {err}"),
               );
            }
         },
         Err(reason) => {
            let title = format!("{} Permissions", author_name(&author));
            if let Err(err) = open_error(&title, &reason) {
               write(
                  Level::Warn,
                  &format!("permissions-viewer: open page failed: {err}"),
               );
            }
         },
      }
   }

   fn render(_tag: u32, id: u64) -> Option<Rendered> {
      let key = (current_place().channel?, id);
      let summary = SUMMARY.with_borrow(|summary| summary.get(&key).cloned());
      let stale = summary
         .as_ref()
         .is_none_or(|(_, at)| now().saturating_sub(*at) > SUMMARY_TTL_MS);
      if stale && PENDING.with_borrow_mut(|pending| pending.insert(key)) {
         defer(SECTION_TAG, id);
      }
      let (text, _) = summary?;
      if text.is_empty() {
         return None;
      }
      Some(Rendered {
         pieces: vec![Piece {
            text,
            color: None,
            icons: Vec::new(),
         }],
         tint:   None,
      })
   }

   async fn deferred(_tag: u32, id: u64) {
      let Some(channel_id) = current_place().channel else {
         return;
      };
      let key = (channel_id, id);
      let text = match load(channel_id, id, now()).await {
         Ok(loaded) => profile_text(&loaded.permissions),
         Err(err) => {
            write(Level::Warn, &format!("permissions-viewer: {err}"));
            SUMMARY
               .with_borrow(|summary| summary.get(&key).map(|(text, _)| text.clone()))
               .unwrap_or_default()
         },
      };
      SUMMARY.with_borrow_mut(|summary| {
         let oldest = summary
            .iter()
            .min_by_key(|(_, (_, at))| *at)
            .map(|(place, _)| *place);
         if summary.len() >= SUMMARY_LIMIT
            && !summary.contains_key(&key)
            && let Some(oldest) = oldest
         {
            summary.remove(&oldest);
         }
         summary.insert(key, (text, now()));
      });
      PENDING.with_borrow_mut(|pending| pending.remove(&key));
      SECTION.with_borrow(|section| {
         if let Some(section) = section.as_ref() {
            section.invalidate(Some(id));
         }
      });
   }
}

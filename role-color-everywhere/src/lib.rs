//! Shows role colors in more places, after Vencord's RoleColorEverywhere.
//!
//! Vencord patches Discord's web components to color mentions, member list role
//! headers, voice users, the reactors list and poll results. Desktop Phoenix
//! draws those in its own Rust code, which no plugin API reaches, so a native
//! library (`native/`) finds them inside Discord's process and swaps in the
//! role colors this half sends it. It asks for the members it draws (`wanted`),
//! and this half answers from Phoenix's cache and the gateway.
//!
//! "Color chat messages" mixes each author's top role color into their
//! messages' text by "Message saturation", like Vencord's `color-mix`.

use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
   },
   fmt::Write as _,
};

use sunbird::plugin::{
   discord::{
      Endpoint,
      Interceptor,
      Method,
      Pattern,
      Request,
      Route,
      observe,
   },
   entities::Body,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      defer,
      now,
      sleep,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   native,
   stores::{
      Cell,
      Rows,
      sql,
   },
   ui::{
      Decorator,
      Rendered,
      decorate,
   },
};
use sunbird_sdk::{
   Api,
   Event,
};

/// The library, pinned by hash. Set when building, so a release and the library
/// it was built with always match.
const LIBRARY: Option<(&str, &str)> = pinned(
   option_env!("ROLE_COLOR_EVERYWHERE_NATIVE_MACOS_ARM64_URL"),
   option_env!("ROLE_COLOR_EVERYWHERE_NATIVE_MACOS_ARM64_SHA256"),
);

const fn pinned(
   url: Option<&'static str>,
   sha256: Option<&'static str>,
) -> Option<(&'static str, &'static str)> {
   match (url, sha256) {
      (Some(url), Some(sha256)) => Some((url, sha256)),
      _ => None,
   }
}

/// How often the library is asked which members it drew without a color.
const POLL_MS: u32 = 100;
/// How long a batch of messages to look up waits for more.
const BATCH_MS: u32 = 50;
/// How long the role tables wait for more changes before they're sent.
const PUSH_MS: u32 = 250;
/// How long a member's roles from the cache are trusted.
const TTL_MS: u64 = 60_000;
/// How long before something not in Phoenix's cache is looked for again.
const RETRY_MS: u64 = 5_000;
/// How long before a message not cached yet is drawn again, once Phoenix may
/// have written it.
const REDRAW_MS: u32 = 6_000;
/// The most of each table kept.
const LIMIT: usize = 8192;
/// The servers the library names the reactors list and poll results by, which
/// no real server has: those lists don't say which server they're in.
const REACTORS: &str = "0";
const VOTERS: &str = "1";

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   GuildCreate,
   RoleCreate,
   RoleUpdate,
   RoleDelete,
   MemberUpdate,
   VoiceState,
   MessageCreate,
   History,
   Lists,
   Tint,
   Poll,
   Push,
   Lookup,
   Redraw,
   Guild,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "memberList",
      title = "Member list",
      description = "Show role colors in member list role headers",
      default = true
   )]
   member_list:         bool,
   #[setting(
      key = "voiceUsers",
      title = "Voice users",
      description = "Show role colors in the voice channel user list",
      default = true
   )]
   voice_users:         bool,
   #[setting(
      key = "reactorsList",
      title = "Reactors list",
      description = "Show role colors in the reactors list",
      default = true
   )]
   reactors_list:       bool,
   #[setting(
      key = "pollResults",
      title = "Poll results",
      description = "Show role colors in poll results",
      default = true
   )]
   poll_results:        bool,
   #[setting(
      key = "chatMentions",
      title = "Mentions",
      description = "Show role colors on user mentions in chat",
      default = true
   )]
   chat_mentions:       bool,
   #[setting(
      key = "gradients",
      title = "Role gradients",
      description = "Draw gradient roles' colors as gradients wherever role colors are shown",
      default = true
   )]
   gradients:           bool,
   #[setting(
      key = "colorChatMessages",
      title = "Color chat messages",
      description = "Color chat messages based on the author's role color",
      default = true
   )]
   color_chat_messages: bool,
   #[setting(
      key = "messageSaturation",
      title = "Message saturation",
      description = "Intensity of message coloring, from 0 to 100",
      default = 30.0
   )]
   message_saturation:  f64,
}

#[derive(Clone, Default)]
struct Role {
   guild:     Option<String>,
   position:  i64,
   /// The role's color, its gradient's first when it has one; 0 for none.
   color:     u32,
   /// The rest of its gradient, if it has one.
   secondary: Option<u32>,
   tertiary:  Option<u32>,
}

/// Where a message came from.
#[derive(Clone)]
struct Origin {
   channel: String,
   author:  String,
   guild:   Option<String>,
}

/// A member's roles from the cache, and when they were read.
struct Cached {
   at:    u64,
   roles: Option<Vec<String>>,
}

#[derive(Default)]
struct State {
   library:       Option<u32>,
   roles:         HashMap<String, Role>,
   /// When each server's roles were last read again for a role not seen yet.
   reread:        HashMap<String, u64>,
   /// Members' roles from the gateway, fresher than the cache, by `guild:user`.
   live:          HashMap<String, Vec<String>>,
   cached:        HashMap<String, Cached>,
   /// Each channel's server, `None` for a DM.
   channels:      HashMap<String, Option<String>>,
   origins:       HashMap<u64, Origin>,
   /// Messages waiting to be looked up in the cache, and when each was last
   /// looked for.
   lookup:        HashSet<u64>,
   asked:         HashMap<u64, u64>,
   redrawn:       HashSet<u64>,
   /// Members whose colors the library has, as `server:user`, so a change is
   /// sent again.
   sent:          HashSet<String>,
   /// The server of each person in the reactors list or poll results Discord
   /// sent last.
   context:       HashMap<String, String>,
   /// The server mentions take colors from, as last sent.
   open_guild:    Option<String>,
   /// The server whose channel is open, for gradients.
   view_guild:    Option<String>,
   /// Work deferred once at a time.
   pushing:       bool,
   looking:       bool,
   tint:          Option<Decorator>,
   subscriptions: Vec<Subscription>,
   interceptors:  Vec<Interceptor>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

fn warn(text: &str) {
   write(Level::Warn, text);
}

/// Runs export `name` of the library with `arg`.
fn call(name: &str, arg: &str) -> Option<String> {
   let library = STATE.with_borrow(|state| state.library)?;
   match native::call(library, name, arg.as_bytes()) {
      Ok(reply) => reply.and_then(|bytes| String::from_utf8(bytes).ok()),
      Err(err) => {
         warn(&format!("{name}: {err}"));
         None
      },
   }
}

/// Keeps at most [`LIMIT`] of `map`, dropping arbitrary entries past it.
fn bound<K: Clone + Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>) {
   if map.len() > LIMIT
      && let Some(key) = map.keys().next().cloned()
   {
      map.remove(&key);
   }
}

/// A snowflake as Phoenix's cache keys it.
fn pad(id: &str) -> String {
   format!("{id:0>20}")
}

fn unpad(key: &str) -> String {
   let id = key.trim_start_matches('0');
   if id.is_empty() {
      "0".to_owned()
   } else {
      id.to_owned()
   }
}

fn cell(rows: &Rows, column: &str, row: usize) -> Option<String> {
   let index = rows.columns.iter().position(|name| name == column)?;
   match rows.rows.get(row)?.get(index)? {
      Cell::Text(text) => Some(text.clone()),
      Cell::Integer(value) => Some(value.to_string()),
      _ => None,
   }
}

fn text(value: &Value, key: &str) -> Option<String> {
   value
      .get(key)
      .and_then(|field| field.text())
      .filter(|text| !text.is_empty())
}

/// A JSON color, which Discord sends as a number; 0 for none.
fn rgb(value: Option<Value>) -> Option<u32> {
   value
      .and_then(|value| value.unsigned())
      .map(|rgb| (rgb & 0xFF_FFFF) as u32)
}

/// The members of `list`: a JSON list, or an object by id.
fn members_of(list: &Value) -> Vec<Value> {
   let items = list.items();
   if items.is_empty() {
      list.entries().into_iter().map(|(_, item)| item).collect()
   } else {
      items
   }
}

/// Notes `roles` of server `guild`.
fn note_roles(guild: Option<&str>, roles: &Value) {
   let list = members_of(roles);
   STATE.with_borrow_mut(|state| {
      for role in &list {
         let Some(id) = text(role, "id") else {
            continue;
         };
         let colors = role.get("colors");
         let primary = colors
            .as_ref()
            .and_then(|colors| rgb(colors.get("primary_color")))
            .unwrap_or(0);
         let color = if primary == 0 {
            rgb(role.get("color")).unwrap_or(0)
         } else {
            primary
         };
         let gradient = |key: &str| {
            (primary != 0)
               .then(|| colors.as_ref().and_then(|colors| rgb(colors.get(key))))
               .flatten()
         };
         let entry = state.roles.entry(id).or_default();
         if let Some(guild) = guild {
            entry.guild = Some(guild.to_owned());
         }
         entry.position = role
            .get("position")
            .and_then(|position| position.integer())
            .unwrap_or(0);
         entry.color = color;
         entry.secondary = gradient("secondary_color");
         entry.tertiary = gradient("tertiary_color");
      }
   });
}

/// Sends the role tables soon, once changes stop coming.
fn push_roles() {
   let start = STATE.with_borrow_mut(|state| !std::mem::replace(&mut state.pushing, true));
   if start {
      defer(Hook::Push.into(), 0);
   }
}

/// `rrggbb:rrggbb[:rrggbb]` for each gradient role of the open server, primary
/// first. Text in a gradient role's primary color is drawn as its gradient, and
/// the library knows text only by its color, so other servers' gradients stay
/// out, and so does a gradient whose primary color a plain role of the open
/// server also has: that role's names would take it too.
fn gradient_table(state: &State) -> String {
   let Some(view) = &state.view_guild else {
      return String::new();
   };
   let mut table = HashMap::new();
   let mut plain = HashSet::new();
   for role in state
      .roles
      .values()
      .filter(|role| role.guild.as_ref() == Some(view))
   {
      match role.secondary {
         Some(secondary) if role.color != 0 => {
            let mut gradient = format!("{:06x}:{secondary:06x}", role.color);
            if let Some(tertiary) = role.tertiary {
               let _ = write!(gradient, ":{tertiary:06x}");
            }
            table.insert(role.color, gradient);
         },
         _ if role.color != 0 => {
            plain.insert(role.color);
         },
         _ => {},
      }
   }
   table
      .into_iter()
      .filter(|(primary, _)| !plain.contains(primary))
      .map(|(_, gradient)| gradient)
      .collect::<Vec<_>>()
      .join(",")
}

fn send_roles() {
   let options = Options::load();
   let (roles, gradients) = STATE.with_borrow(|state| {
      let roles = if options.member_list {
         state
            .roles
            .iter()
            .filter(|(_, role)| role.color != 0)
            .map(|(id, role)| format!("{id}:{:x}", role.color))
            .collect::<Vec<_>>()
            .join(",")
      } else {
         String::new()
      };
      (
         roles,
         if options.gradients {
            gradient_table(state)
         } else {
            String::new()
         },
      )
   });
   call("set_roles", &roles);
   call("set_gradients", &gradients);
}

async fn rows(query: &str, args: Vec<String>) -> Option<Rows> {
   match sql(query.to_owned(), args).await {
      Ok(rows) => Some(rows),
      Err(err) => {
         warn(&format!("could not read Phoenix's cache: {err}"));
         None
      },
   }
}

async fn load_all_roles() {
   let Some(rows) = rows(
      "SELECT CAST(k AS TEXT) AS k, json_extract(CAST(v AS TEXT), '$.roles') AS r FROM guilds",
      Vec::new(),
   )
   .await
   else {
      return;
   };
   for row in 0..rows.rows.len() {
      let (Some(key), Some(roles)) = (
         cell(&rows, "k", row),
         cell(&rows, "r", row).and_then(|roles| Value::parse(&roles)),
      ) else {
         continue;
      };
      note_roles(Some(&unpad(&key)), &roles);
   }
   push_roles();
}

/// A server's roles again, when a member has a role not seen yet: Phoenix fills
/// in a server's cache when it's opened, after its roles were first read.
async fn reread_roles(guild: &str) {
   let due = STATE.with_borrow_mut(|state| {
      let at = now();
      if state
         .reread
         .get(guild)
         .is_some_and(|&last| at - last < RETRY_MS)
      {
         return false;
      }
      state.reread.insert(guild.to_owned(), at);
      true
   });
   if !due {
      return;
   }
   let query = "SELECT json_extract(CAST(v AS TEXT), '$.roles') AS r FROM guilds WHERE k = ?";
   if let Some(roles) = rows(query, vec![pad(guild)])
      .await
      .and_then(|rows| cell(&rows, "r", 0))
      .and_then(|roles| Value::parse(&roles))
   {
      note_roles(Some(guild), &roles);
      push_roles();
   }
}

/// A channel's server, `None` for a DM or a channel not cached.
async fn guild_of(channel: &str) -> Option<String> {
   if let Some(guild) = STATE.with_borrow(|state| state.channels.get(channel).cloned()) {
      return guild;
   }
   // A channel the cache doesn't have counts as a DM, so it isn't asked for on
   // every draw.
   let rows = rows("SELECT k FROM channels WHERE k LIKE ? LIMIT 1", vec![
      format!("%:{}", pad(channel)),
   ])
   .await?;
   let guild = cell(&rows, "k", 0)
      .and_then(|key| key.split(':').next().map(unpad))
      .filter(|guild| guild != "0");
   STATE.with_borrow_mut(|state| {
      state.channels.insert(channel.to_owned(), guild.clone());
      bound(&mut state.channels);
   });
   guild
}

/// A member's roles, from the gateway or the cache; `None` while they aren't
/// known.
async fn member_roles(guild: &str, user: &str) -> Option<Vec<String>> {
   let key = format!("{guild}:{user}");
   let known = STATE.with_borrow(|state| {
      state.live.get(&key).cloned().map(Some).or_else(|| {
         state
            .cached
            .get(&key)
            .filter(|cached| {
               now() - cached.at
                  < if cached.roles.is_some() {
                     TTL_MS
                  } else {
                     RETRY_MS
                  }
            })
            .map(|cached| cached.roles.clone())
      })
   });
   if let Some(roles) = known {
      return roles;
   }
   let query =
      "SELECT json_extract(CAST(v AS TEXT), '$.roles') AS r FROM members WHERE k = ? LIMIT 1";
   let roles = rows(query, vec![format!("{}:{}", pad(guild), pad(user))])
      .await
      .and_then(|rows| cell(&rows, "r", 0))
      .and_then(|roles| Value::parse(&roles))
      .map(|roles| {
         roles
            .items()
            .iter()
            .filter_map(|role| role.text())
            .collect::<Vec<_>>()
      });
   STATE.with_borrow_mut(|state| {
      state.cached.insert(key, Cached {
         at:    now(),
         roles: roles.clone(),
      });
      bound(&mut state.cached);
   });
   roles
}

/// The color of a member's highest role that has one, like Discord's
/// `colorString`: 0 for none, `None` while their roles aren't known.
async fn member_color(guild: &str, user: &str) -> Option<u32> {
   let ids = member_roles(guild, user).await?;
   if STATE.with_borrow(|state| ids.iter().any(|id| !state.roles.contains_key(id))) {
      reread_roles(guild).await;
   }
   STATE.with_borrow(|state| {
      let top = ids
         .iter()
         .filter_map(|id| state.roles.get(id))
         .filter(|role| role.color != 0)
         .max_by_key(|role| role.position);
      Some(top.map_or(0, |role| role.color))
   })
}

/// Sends the library the colors of `keys` (`server:user`) it can find. `reset`
/// forgets the rest first.
async fn send_members(keys: Vec<String>, reset: bool) {
   let options = Options::load();
   let mut entries = Vec::new();
   for key in keys {
      let Some((server, user)) = key.split_once(':') else {
         continue;
      };
      let guild = match server {
         REACTORS | VOTERS => {
            let shown = if server == REACTORS {
               options.reactors_list
            } else {
               options.poll_results
            };
            if !shown {
               continue;
            }
            STATE.with_borrow(|state| state.context.get(user).cloned())
         },
         _ if options.voice_users || options.chat_mentions => Some(server.to_owned()),
         _ => None,
      };
      let Some(guild) = guild else {
         continue;
      };
      let Some(rgb) = member_color(&guild, user).await else {
         continue;
      };
      STATE.with_borrow_mut(|state| state.sent.insert(key.clone()));
      entries.push(format!("{key}:{rgb:x}"));
   }
   if !entries.is_empty() || reset {
      call(
         "set_members",
         &format!("{}{}", if reset { "!" } else { "" }, entries.join(",")),
      );
   }
}

/// Forgets every member's color; the library asks again for those it draws.
async fn reset_members() {
   STATE.with_borrow_mut(|state| state.sent.clear());
   send_members(Vec::new(), true).await;
}

async fn resend_members() {
   let sent = STATE.with_borrow(|state| state.sent.iter().cloned().collect::<Vec<_>>());
   if !sent.is_empty() {
      send_members(sent, false).await;
   }
}

/// A member's roles from the gateway.
async fn note_member(guild: Option<String>, user: Option<String>, roles: Option<Value>) {
   let (Some(guild), Some(user), Some(roles)) = (guild, user, roles) else {
      return;
   };
   let key = format!("{guild}:{user}");
   let roles = roles
      .items()
      .iter()
      .filter_map(|role| role.text())
      .collect();
   let sent = STATE.with_borrow_mut(|state| {
      state.live.insert(key.clone(), roles);
      bound(&mut state.live);
      state.sent.contains(&key)
   });
   if sent {
      send_members(vec![key], false).await;
   }
}

/// Notes where a message came from.
fn note_origin(message: &Value) {
   let (Some(id), Some(channel), Some(author)) = (
      message
         .get("id")
         .and_then(|id| id.text())
         .and_then(|id| id.parse().ok()),
      text(message, "channel_id"),
      message
         .get("author")
         .as_ref()
         .and_then(|author| text(author, "id")),
   ) else {
      return;
   };
   let guild = text(message, "guild_id");
   STATE.with_borrow_mut(|state| {
      state.origins.insert(id, Origin {
         channel,
         author,
         guild,
      });
      bound(&mut state.origins);
   });
}

/// Sends ahead the colors of the people `messages` mention, so their mentions
/// are drawn colored from the start rather than once the library asks.
async fn prefetch_mentions(guild: Option<String>, messages: &[Value]) {
   let Some(guild) = guild.filter(|_| Options::load().chat_mentions) else {
      return;
   };
   let mut keys = Vec::new();
   for message in messages {
      let Some(mentions) = message.get("mentions") else {
         continue;
      };
      for user in mentions.items() {
         let Some(id) = text(&user, "id") else {
            continue;
         };
         let roles = user.get("member").and_then(|member| member.get("roles"));
         note_member(Some(guild.clone()), Some(id.clone()), roles).await;
         let key = format!("{guild}:{id}");
         if !STATE.with_borrow(|state| state.sent.contains(&key)) && !keys.contains(&key) {
            keys.push(key);
         }
      }
   }
   if !keys.is_empty() {
      send_members(keys, false).await;
   }
}

/// Notes the server of the people in a reactors list or poll results from
/// `channel`.
async fn note_context(channel: &str, users: Option<Value>) {
   let (Some(users), Some(guild)) = (users, guild_of(channel).await) else {
      return;
   };
   let mut changed = Vec::new();
   STATE.with_borrow_mut(|state| {
      for user in users.items() {
         let Some(id) = text(&user, "id") else {
            continue;
         };
         if state.context.get(&id) == Some(&guild) {
            continue;
         }
         state.context.insert(id.clone(), guild.clone());
         bound(&mut state.context);
         for server in [REACTORS, VOTERS] {
            let key = format!("{server}:{id}");
            if state.sent.contains(&key) {
               changed.push(key);
            }
         }
      }
   });
   if !changed.is_empty() {
      send_members(changed, false).await;
   }
}

/// The channel a `/channels/{channel}/...` path is under.
fn channel_in(path: &str) -> Option<&str> {
   let rest = path.strip_prefix("/channels/")?;
   let channel = &rest[..rest.find('/')?];
   channel
      .bytes()
      .all(|byte| byte.is_ascii_digit())
      .then_some(channel)
}

/// Notes the server whose channel is open, from a message drawn in it.
fn note_open(guild: Option<&String>) {
   let (gradients, mentions) = STATE.with_borrow_mut(|state| {
      let gradients = state.view_guild.as_ref() != guild;
      if gradients {
         state.view_guild = guild.cloned();
      }
      let open = Options::load()
         .chat_mentions
         .then(|| guild.cloned())
         .flatten()
         .unwrap_or_else(|| "0".to_owned());
      let mentions = state.open_guild.as_ref() != Some(&open);
      if mentions {
         state.open_guild = Some(open);
      }
      (gradients, mentions)
   });
   if gradients {
      push_roles();
   }
   if mentions {
      defer(Hook::Guild.into(), 0);
   }
}

/// Redraws `id`'s tint, or every message's.
fn redraw(id: Option<u64>) {
   STATE.with_borrow(|state| {
      if let Some(tint) = &state.tint {
         tint.invalidate(id);
      }
   });
}

/// Looks up where the waiting messages came from, together: Phoenix's cache
/// keys messages `…:<id>`, which takes a scan of the table to find.
async fn look_up() {
   sleep(BATCH_MS).await;
   let ids = STATE.with_borrow_mut(|state| {
      state.looking = false;
      state.lookup.drain().collect::<Vec<_>>()
   });
   let mut found = HashSet::new();
   for part in ids.chunks(500) {
      let query = format!(
         "SELECT k, json_extract(CAST(v AS TEXT), '$.channel_id') AS c, json_extract(CAST(v AS \
          TEXT), '$.author.id') AS a, json_extract(CAST(v AS TEXT), '$.guild_id') AS g FROM \
          messages WHERE substr(k, -20) IN ({})",
         vec!["?"; part.len()].join(",")
      );
      let Some(rows) = rows(&query, part.iter().map(|id| pad(&id.to_string())).collect()).await
      else {
         continue;
      };
      STATE.with_borrow_mut(|state| {
         for row in 0..rows.rows.len() {
            let (Some(key), Some(channel), Some(author)) = (
               cell(&rows, "k", row),
               cell(&rows, "c", row),
               cell(&rows, "a", row),
            ) else {
               continue;
            };
            let Ok(id) = unpad(&key[key.len().saturating_sub(20)..]).parse() else {
               continue;
            };
            state.origins.insert(id, Origin {
               channel,
               author,
               guild: cell(&rows, "g", row),
            });
            found.insert(id);
         }
         bound(&mut state.origins);
      });
   }
   for id in ids {
      if found.contains(&id) {
         redraw(Some(id));
      } else if STATE.with_borrow_mut(|state| state.redrawn.insert(id)) {
         // Desktop keeps the answer until it's asked again, so ask once more
         // after Phoenix may have written the message.
         defer(Hook::Redraw.into(), id);
      }
   }
}

/// Asks for `id`'s origin to be looked up, unless it was looked for just now.
fn want_origin(id: u64) {
   let start = STATE.with_borrow_mut(|state| {
      let at = now();
      if state
         .asked
         .get(&id)
         .is_some_and(|&last| at - last < RETRY_MS)
      {
         return false;
      }
      state.asked.insert(id, at);
      bound(&mut state.asked);
      state.lookup.insert(id);
      !std::mem::replace(&mut state.looking, true)
   });
   if start {
      defer(Hook::Lookup.into(), 0);
   }
}

/// A message's tint from what's known now; asks for what isn't, and draws it
/// again once known.
fn tint(id: u64) -> Option<Rendered> {
   let Some(origin) = STATE.with_borrow(|state| state.origins.get(&id).cloned()) else {
      want_origin(id);
      return None;
   };
   let guild = origin.guild.clone().or_else(|| {
      STATE.with_borrow(|state| state.channels.get(&origin.channel).cloned().flatten())
   });
   let known = origin.guild.is_some()
      || STATE.with_borrow(|state| state.channels.contains_key(&origin.channel));
   if !known {
      defer(Hook::Redraw.into(), id);
      return None;
   }
   note_open(guild.as_ref());
   let options = Options::load();
   // Sunbird mixes the tint into the text's own color, its alpha the share; no
   // alpha counts as opaque.
   let share = (options.message_saturation.clamp(0.0, 100.0) * 2.55).round() as u32;
   let guild = guild?;
   if !options.color_chat_messages || share == 0 {
      return None;
   }
   let key = format!("{guild}:{}", origin.author);
   // `None` while the author's roles haven't been looked for; `Some(0)` for no
   // color, or for an author the cache doesn't have.
   let color = STATE.with_borrow(|state| {
      let roles = match (state.live.get(&key), state.cached.get(&key)) {
         (Some(roles), _) => roles,
         (None, Some(cached)) => cached.roles.as_ref()?,
         (None, None) => return None,
      };
      let top = roles
         .iter()
         .filter_map(|id| state.roles.get(id))
         .filter(|role| role.color != 0)
         .max_by_key(|role| role.position);
      Some(top.map_or(0, |role| role.color))
   });
   let color = match color {
      Some(color) => color,
      None if STATE.with_borrow(|state| state.cached.contains_key(&key)) => 0,
      None => {
         defer(Hook::Redraw.into(), id);
         return None;
      },
   };
   (color != 0).then(|| {
      Rendered {
         pieces: Vec::new(),
         tint:   Some((share << 24) | color),
      }
   })
}

struct RoleColorEverywhere;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [gateway, discord_read, native],
   description: "Shows role colors in the member list role headers, voice users, mentions, the reactors list, poll results and chat messages",
   version: "0.1.0",
   author: "KingFish, lewisakura, AutumnVN, Kyuuhachi, jamesbt365 (Vencord)",
   platform: ["macos-arm64"],
   min_sunbird: "2026.12.06.2239",
   warning: "Downloads and runs native code inside Discord to draw role colors where Discord draws none",
)]
impl Plugin for RoleColorEverywhere {
   async fn init() -> Result<(), String> {
      let (url, sha256) = LIBRARY.ok_or("no native library for this platform in this build")?;
      let library = native::load(url.to_owned(), sha256.to_owned()).await?;
      STATE.with_borrow_mut(|state| state.library = Some(library));
      if let Some(status) = call("status", "") {
         write(Level::Info, &status);
      }

      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let subscriptions = vec![
         subscribe(Hook::GuildCreate.into(), Event::GuildCreate.name(), all)?,
         subscribe(Hook::RoleCreate.into(), "GUILD_ROLE_CREATE", all)?,
         subscribe(Hook::RoleUpdate.into(), "GUILD_ROLE_UPDATE", all)?,
         subscribe(Hook::RoleDelete.into(), "GUILD_ROLE_DELETE", all)?,
         subscribe(Hook::MemberUpdate.into(), "GUILD_MEMBER_UPDATE", all)?,
         subscribe(Hook::VoiceState.into(), "VOICE_STATE_UPDATE", all)?,
         subscribe(Hook::MessageCreate.into(), Event::MessageCreate.name(), all)?,
      ];
      // Channel history, before Phoenix lays it out, and the reactors lists and
      // poll results Discord sends.
      let interceptors = vec![
         observe(Hook::History.into(), &Route {
            method:   Some(Method::Get),
            endpoint: Endpoint::Named(Api::Messages.name().to_owned()),
         }),
         observe(Hook::Lists.into(), &Route {
            method:   Some(Method::Get),
            endpoint: Endpoint::Path(Pattern {
               prefix: "/channels/".to_owned(),
               suffix: None,
            }),
         }),
      ];
      // A Sunbird without `message-text` still colors everything else.
      let tint = decorate(Hook::Tint.into(), "message-text", 0)
         .inspect_err(|err| {
            write(
               Level::Warn,
               &format!("chat messages stay uncolored: {err:?}"),
            )
         })
         .ok();
      STATE.with_borrow_mut(|state| {
         state.subscriptions = subscriptions;
         state.interceptors = interceptors;
         state.tint = tint;
      });

      load_all_roles().await;
      defer(Hook::Poll.into(), 0);
      Ok(())
   }

   async fn setting_changed(key: OptionsKey, _options: Options) {
      match key {
         OptionsKey::MemberList | OptionsKey::Gradients => push_roles(),
         OptionsKey::VoiceUsers | OptionsKey::ReactorsList | OptionsKey::PollResults => {
            reset_members().await
         },
         OptionsKey::ChatMentions => {
            STATE.with_borrow_mut(|state| state.open_guild = None);
            reset_members().await;
            redraw(None);
         },
         OptionsKey::ColorChatMessages | OptionsKey::MessageSaturation => redraw(None),
      }
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      match tag {
         Hook::GuildCreate | Hook::RoleCreate | Hook::RoleUpdate | Hook::RoleDelete => {
            match tag {
               Hook::GuildCreate => {
                  if let Some(roles) = json.get("roles") {
                     note_roles(text(&json, "id").as_deref(), &roles);
                  }
               },
               Hook::RoleDelete => {
                  if let Some(id) = text(&json, "role_id") {
                     STATE.with_borrow_mut(|state| state.roles.remove(&id));
                  }
               },
               _ => {
                  if let Some(role) = json.get("role") {
                     let list = Value::parse(&format!("[{}]", role.to_text())).unwrap_or(role);
                     note_roles(text(&json, "guild_id").as_deref(), &list);
                  }
               },
            }
            push_roles();
            resend_members().await;
         },
         Hook::MemberUpdate | Hook::VoiceState => {
            let member = json.get("member");
            let user = text(&json, "user_id")
               .or_else(|| json.get("user").as_ref().and_then(|user| text(user, "id")))
               .or_else(|| {
                  member
                     .as_ref()
                     .and_then(|member| member.get("user"))
                     .as_ref()
                     .and_then(|user| text(user, "id"))
               });
            let roles = json
               .get("roles")
               .or_else(|| member.and_then(|member| member.get("roles")));
            note_member(text(&json, "guild_id"), user, roles).await;
         },
         Hook::MessageCreate => {
            note_origin(&json);
            let guild = text(&json, "guild_id");
            let author = json
               .get("author")
               .as_ref()
               .and_then(|author| text(author, "id"));
            let roles = json.get("member").and_then(|member| member.get("roles"));
            note_member(guild.clone(), author, roles).await;
            prefetch_mentions(guild, &[json]).await;
         },
         _ => {},
      }
   }

   async fn discord_response(tag: Hook, request: Request, status: u16, body: &Body) {
      if !(200..300).contains(&status) {
         return;
      }
      let Some(json) = body.json() else {
         return;
      };
      match tag {
         Hook::History => {
            let messages = json.items();
            for message in &messages {
               note_origin(message);
            }
            if let Some(channel) = request.channel {
               let guild = guild_of(&channel.to_string()).await;
               prefetch_mentions(guild, &messages).await;
            }
         },
         Hook::Lists => {
            let Some(channel) = channel_in(&request.path) else {
               return;
            };
            let options = Options::load();
            if request.path.contains("/reactions/") && options.reactors_list {
               note_context(channel, Some(json)).await;
            } else if request.path.contains("/polls/") && options.poll_results {
               note_context(channel, json.get("users")).await;
            }
         },
         _ => {},
      }
   }

   async fn deferred(tag: Hook, id: u64) {
      match tag {
         Hook::Poll => {
            sleep(POLL_MS).await;
            if let Some(wanted) = call("wanted", "").filter(|wanted| !wanted.is_empty()) {
               send_members(wanted.split(',').map(str::to_owned).collect(), false).await;
            }
            defer(Hook::Poll.into(), 0);
         },
         Hook::Push => {
            sleep(PUSH_MS).await;
            STATE.with_borrow_mut(|state| state.pushing = false);
            send_roles();
         },
         Hook::Lookup => look_up().await,
         Hook::Guild => {
            if let Some(guild) = STATE.with_borrow(|state| state.open_guild.clone()) {
               call("set_guild", &guild);
               // Messages laid out before keep the last server's colors in
               // their mentions.
               redraw(None);
            }
         },
         Hook::Redraw => {
            // What the tint waits on, then the tint again.
            if let Some(origin) = STATE.with_borrow(|state| state.origins.get(&id).cloned()) {
               let guild = match origin.guild {
                  Some(guild) => Some(guild),
                  None => guild_of(&origin.channel).await,
               };
               if let Some(guild) = guild {
                  member_color(&guild, &origin.author).await;
               }
               redraw(Some(id));
            } else {
               sleep(REDRAW_MS).await;
               redraw(Some(id));
            }
         },
         _ => {},
      }
   }

   fn render(tag: Hook, id: u64) -> Option<Rendered> {
      if tag == Hook::Tint { tint(id) } else { None }
   }
}

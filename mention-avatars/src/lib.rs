//! Shows avatars in user mentions and role icons in role mentions, after
//! Vencord's MentionAvatars.
//!
//! Desktop Phoenix lays out mentions in its own Rust code, which no plugin API
//! reaches, so a native library (`native/`) draws them inside Discord's
//! process. This half loads it, reads every role's icon and every user's avatar
//! from Phoenix's cache, and sends it the hashes, then keeps them current from
//! the gateway and from channel history as it loads.

use std::{
   cell::RefCell,
   collections::HashMap,
   fmt::Write as _,
};

use sunbird::plugin::{
   discord::{
      Endpoint,
      Interceptor,
      Method,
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
};
use sunbird_sdk::{
   Api,
   Event,
};

/// The library, pinned by hash. Set when building, so a release and the library
/// it was built with always match.
const LIBRARY: Option<(&str, &str)> = pinned(
   option_env!("MENTION_AVATARS_NATIVE_MACOS_ARM64_URL"),
   option_env!("MENTION_AVATARS_NATIVE_MACOS_ARM64_SHA256"),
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

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   GuildCreate,
   RoleCreate,
   RoleUpdate,
   RoleDelete,
   MessageCreate,
   MessageUpdate,
   UserUpdate,
   History,
}

#[derive(Default)]
struct State {
   library:       Option<u32>,
   /// Each role's icon, by role id: an uploaded icon's hash, or `u` and a
   /// unicode emoji's UTF-8 in hex. Role ids are unique across servers.
   icons:         HashMap<String, String>,
   /// Each user's avatar hash as last sent, empty for a default avatar.
   avatars:       HashMap<String, String>,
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

/// `text`'s UTF-8 in hex.
fn hex(text: &str) -> String {
   text.bytes().fold(String::new(), |mut out, byte| {
      let _ = write!(out, "{byte:02x}");
      out
   })
}

/// A role's icon as the library takes it, if it has one.
fn icon_of(role: &Value) -> Option<String> {
   if let Some(hash) = role
      .get("icon")
      .and_then(|icon| icon.text())
      .filter(|hash| !hash.is_empty())
   {
      return Some(hash);
   }
   let emoji = role
      .get("unicode_emoji")
      .and_then(|emoji| emoji.text())
      .filter(|emoji| !emoji.is_empty())?;
   Some(format!("u{}", hex(&emoji)))
}

/// Notes `roles` (a list, or an object by id) and reports whether any icon
/// changed.
fn note_roles(roles: &Value) -> bool {
   let list = match roles.items() {
      items if !items.is_empty() => items,
      _ => roles.entries().into_iter().map(|(_, role)| role).collect(),
   };
   STATE.with_borrow_mut(|state| {
      let mut changed = false;
      for role in &list {
         let Some(id) = role.get("id").and_then(|id| id.text()) else {
            continue;
         };
         let icon = icon_of(role);
         if state.icons.get(&id) != icon.as_ref() {
            changed = true;
            match icon {
               Some(icon) => state.icons.insert(id, icon),
               None => state.icons.remove(&id),
            };
         }
      }
      changed
   })
}

/// Sends the library every role's icon.
fn push_icons() {
   let table = STATE.with_borrow(|state| {
      state
         .icons
         .iter()
         .map(|(id, icon)| format!("{id}:{icon}"))
         .collect::<Vec<_>>()
         .join(",")
   });
   call("set_icons", &table);
}

/// Sends the library the avatars in `users` it doesn't have yet, as `(id,
/// hash)`.
fn note_users(users: impl IntoIterator<Item = (String, String)>) {
   let fresh = STATE.with_borrow_mut(|state| {
      let mut fresh = Vec::new();
      for (id, hash) in users {
         if id != "0" && state.avatars.get(&id) != Some(&hash) {
            fresh.push(format!("{id}:{hash}"));
            state.avatars.insert(id, hash);
         }
      }
      fresh
   });
   if !fresh.is_empty() {
      call("set_avatars", &fresh.join(","));
   }
}

/// A user object's `(id, avatar hash)`.
fn user_of(user: &Value) -> Option<(String, String)> {
   let id = user.get("id")?.text()?;
   let hash = user
      .get("avatar")
      .and_then(|hash| hash.text())
      .unwrap_or_default();
   Some((id, hash))
}

/// A message's author and the users it mentions.
fn users_in(message: &Value) -> Vec<(String, String)> {
   let mut users = Vec::new();
   users.extend(message.get("author").as_ref().and_then(user_of));
   if let Some(mentions) = message.get("mentions") {
      users.extend(mentions.items().iter().filter_map(user_of));
   }
   users
}

fn cell(rows: &Rows, column: &str, row: usize) -> Option<String> {
   let index = rows.columns.iter().position(|name| name == column)?;
   match rows.rows.get(row)?.get(index)? {
      Cell::Text(text) => Some(text.clone()),
      Cell::Integer(value) => Some(value.to_string()),
      _ => None,
   }
}

async fn load_roles() -> Result<(), String> {
   let rows = sql(
      "SELECT json_extract(CAST(v AS TEXT), '$.roles') AS r FROM guilds".to_owned(),
      Vec::new(),
   )
   .await?;
   for row in 0..rows.rows.len() {
      if let Some(roles) = cell(&rows, "r", row).and_then(|text| Value::parse(&text)) {
         note_roles(&roles);
      }
   }
   push_icons();
   Ok(())
}

async fn load_users() -> Result<(), String> {
   let rows = sql(
      "SELECT json_extract(CAST(v AS TEXT), '$.id') AS i, json_extract(CAST(v AS TEXT), \
       '$.avatar') AS a FROM users"
         .to_owned(),
      Vec::new(),
   )
   .await?;
   note_users((0..rows.rows.len()).filter_map(|row| {
      Some((
         cell(&rows, "i", row)?,
         cell(&rows, "a", row).unwrap_or_default(),
      ))
   }));
   Ok(())
}

struct MentionAvatars;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [gateway, discord_read, native],
   description: "Shows avatars in user mentions and role icons in role mentions",
   version: "0.1.0",
   author: "Ven, SerStars (Vencord)",
   platform: ["macos-arm64"],
   min_sunbird: "2026.12.06.2239",
   warning: "Downloads and runs native code inside Discord to draw avatars and role icons in mentions",
)]
impl Plugin for MentionAvatars {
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
         subscribe(Hook::MessageCreate.into(), Event::MessageCreate.name(), all)?,
         subscribe(Hook::MessageUpdate.into(), Event::MessageUpdate.name(), all)?,
         subscribe(Hook::UserUpdate.into(), Event::UserUpdate.name(), all)?,
      ];
      // Channel history, before Phoenix lays it out.
      let history = observe(Hook::History.into(), &Route {
         method:   Some(Method::Get),
         endpoint: Endpoint::Named(Api::Messages.name().to_owned()),
      });
      STATE.with_borrow_mut(|state| {
         state.subscriptions = subscriptions;
         state.interceptors = vec![history];
      });

      if let Err(err) = load_roles().await {
         warn(&format!("could not read roles from the cache: {err}"));
      }
      if let Err(err) = load_users().await {
         warn(&format!("could not read users from the cache: {err}"));
      }
      Ok(())
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      match tag {
         Hook::GuildCreate => {
            if json.get("roles").is_some_and(|roles| note_roles(&roles)) {
               push_icons();
            }
         },
         Hook::RoleCreate | Hook::RoleUpdate => {
            if let Some(role) = json.get("role")
               && note_roles(&Value::parse(&format!("[{}]", role.to_text())).unwrap_or(role))
            {
               push_icons();
            }
         },
         Hook::RoleDelete => {
            let removed = json
               .get("role_id")
               .and_then(|id| id.text())
               .is_some_and(|id| STATE.with_borrow_mut(|state| state.icons.remove(&id).is_some()));
            if removed {
               push_icons();
            }
         },
         Hook::MessageCreate | Hook::MessageUpdate => note_users(users_in(&json)),
         Hook::UserUpdate => note_users(user_of(&json)),
         Hook::History => {},
      }
   }

   async fn discord_response(_tag: Hook, _request: Request, status: u16, body: &Body) {
      if !(200..300).contains(&status) {
         return;
      }
      if let Some(list) = body.json() {
         note_users(list.items().iter().flat_map(users_in));
      }
   }
}

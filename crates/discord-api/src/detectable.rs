//! Discord's public, credential-free list of games for lazy `<@$GAME_ID>` chat mentions.
//! No account data is sent or received.
use serde::Deserialize;
use std::time::Duration;
use tokio::time::Instant;
use wreq::Client;

/// The published list is a few megabytes of JSON; refuse anything beyond a generous cap.
const MAX_LIST: usize = 24 * 1024 * 1024;
/// The published list holds roughly 24,000 applications.
const MAX_GAMES: usize = 65_536;
const MAX_NAME: usize = 128;

/// Game references need presentation metadata only.
#[derive(Deserialize)]
struct WireGameMention {
	#[serde(default)]
	id: Option<String>,
	#[serde(default)]
	name: Option<String>,
	#[serde(default)]
	icon: Option<String>,
}

/// One client per lookup; no credentials, proxy, redirects, persistence or retries.
pub fn client() -> Result<Client, &'static str> {
	crate::browser_transport(Client::builder())
		.https_only(true)
		.no_proxy()
		.redirect(wreq::redirect::Policy::none())
		.timeout(Duration::from_secs(10))
		.connect_timeout(Duration::from_secs(5))
		.pool_max_idle_per_host(1)
		.build()
		.map_err(|_| "The game catalog is unavailable.")
}

/// Returns the raw list; decoding several megabytes of JSON belongs off the async runtime.
pub async fn download_list(
	client: &Client,
	cooldown: &mut Instant,
) -> Result<Vec<u8>, &'static str> {
	let url = format!("{}/applications/detectable", crate::api_base());
	let failure = "The game catalog is unavailable.";
	if Instant::now() < *cooldown {
		return Err("Game catalog lookup is rate limited. Try again later.");
	}
	let response = client
		.get(&url)
		.timeout(Duration::from_secs(10))
		.send()
		.await
		.map_err(|_| failure)?;
	if response.status() == wreq::StatusCode::TOO_MANY_REQUESTS {
		let seconds = response
			.headers()
			.get(wreq::header::RETRY_AFTER)
			.and_then(|v| v.to_str().ok())
			.and_then(|v| v.parse::<f64>().ok())
			.filter(|v| v.is_finite() && *v >= 0.0)
			.unwrap_or(60.0);
		*cooldown = Instant::now()
			.checked_add(Duration::try_from_secs_f64(seconds.max(1.0)).unwrap_or(Duration::MAX))
			.unwrap_or_else(|| Instant::now() + Duration::from_secs(100 * 365 * 24 * 60 * 60));
		return Err("Game catalog lookup is rate limited. Try again later.");
	}
	if !response.status().is_success() {
		return Err(failure);
	}
	if response
		.content_length()
		.is_some_and(|size| size > MAX_LIST as u64)
	{
		return Err(failure);
	}
	let mut bytes = Vec::new();
	let mut body = std::pin::pin!(response.bytes_stream());
	while let Some(chunk) = futures_util::StreamExt::next(&mut body).await {
		let chunk = chunk.map_err(|_| failure)?;
		if bytes.len() + chunk.len() > MAX_LIST {
			return Err(failure);
		}
		bytes.extend_from_slice(&chunk);
	}
	Ok(bytes)
}

/// The same public list also contains games without local executable detection.
pub fn decode_mentions(bytes: &[u8]) -> Result<Vec<model::GameMention>, &'static str> {
	let failure = "The game catalog is unavailable.";
	if bytes.len() > MAX_LIST {
		return Err(failure);
	}
	let wire: Vec<WireGameMention> = serde_json::from_slice(bytes).map_err(|_| failure)?;
	if wire.len() > MAX_GAMES {
		return Err(failure);
	}
	let games: Vec<_> = wire
		.into_iter()
		.filter_map(|game| {
			let id = game.id?.parse().ok()?;
			let name = game.name?.trim().to_owned();
			if name.is_empty()
				|| name.len() > MAX_NAME
				|| name.chars().any(|c| {
					c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
				}) {
				return None;
			}
			Some(model::GameMention {
				id,
				name,
				icon: game.icon.filter(|hash| model::valid_avatar_hash(hash)),
			})
		})
		.collect();
	if games.is_empty() {
		Err(failure)
	} else {
		Ok(games)
	}
}

#[cfg(test)]
mod mention_tests {
	#[test]
	fn game_mentions_ignore_malformed_executable_metadata() {
		for executables in [
			r#"[{"is_launcher":null}]"#,
			r#"[{"name":42,"is_launcher":"yes"}]"#,
			r#"{"unexpected":true}"#,
		] {
			let list = format!(
				r#"[{{"id":"42","name":"Deadlock","icon":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","executables":{executables}}},{{"id":"43","name":"Dead Space"}}]"#
			);
			let games = super::decode_mentions(list.as_bytes()).unwrap();
			assert_eq!(games.len(), 2);
			assert_eq!(games[0].id, model::Id(42));
			assert_eq!(games[0].name, "Deadlock");
			assert_eq!(
				games[0].icon.as_deref(),
				Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
			);
		}
	}

	#[test]
	fn catalog_keeps_games_without_executables_and_validates_icons() {
		let games = super::decode_mentions(
			br#"[
			{"id":"42","name":"Deadlock","icon":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
			{"id":"43","name":"Dead Space","icon":"../private"},
			{"id":"44","name":"Bad\nName"},
			{"id":"0","name":"Zero"}
		]"#,
		)
		.unwrap();
		assert_eq!(games.len(), 2);
		assert_eq!(games[0].name, "Deadlock");
		assert_eq!(
			games[0].icon.as_deref(),
			Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
		);
		assert!(games[1].icon.is_none());
		assert!(super::decode_mentions(b"[]").is_err());
	}
}

use crate::{DiscordApi, Extras, Failure};
use discord_protocol::activity_sharing::{self, MAX_SETTINGS_RESPONSE, Settings};
use wreq::Method;

impl DiscordApi {
	async fn read_settings(&self, advisory: bool) -> Result<Settings, Failure> {
		let bytes = self
			.request_with_content(
				Method::GET,
				"/users/@me/settings-proto/1",
				None,
				MAX_SETTINGS_RESPONSE,
				Extras {
					advisory,
					..Extras::default()
				},
			)
			.await?;
		activity_sharing::decode_response(&bytes).map_err(|_| {
			Failure::ProtocolAt("Discord status settings are unavailable or unsupported")
		})
	}

	pub async fn account_presence(&self) -> Result<model::OwnPresence, Failure> {
		self.account_status().await.map(|(presence, _)| presence)
	}

	/// Status plus the inactivity timeout (seconds) from one settings read.
	pub async fn account_status(&self) -> Result<(model::OwnPresence, Option<u32>), Failure> {
		status_from(self.read_settings(false).await?)
	}

	/// [`Self::account_status`] for the read before identify. Some accounts get HTTP 401 here
	/// (unverified why), so a rejection does not end the session before the Gateway answers;
	/// an invalid token still ends it through Gateway close 4004.
	pub async fn account_status_before_ready(
		&self,
	) -> Result<(model::OwnPresence, Option<u32>), Failure> {
		status_from(self.read_settings(true).await?)
	}

	/// Writes `voice_and_video.afk_timeout`, the account's Idle-after setting.
	pub async fn set_idle_timeout(&self, secs: u32) -> Result<(), Failure> {
		const UNCONFIRMED: Failure =
			Failure::ProtocolAt("Discord idle timeout was not confirmed; refresh before retrying");
		let current = self.read_settings(false).await?;
		if current.afk_timeout == Some(secs) {
			return Ok(());
		}
		let patch =
			activity_sharing::encode_afk_timeout(&current, secs).map_err(|_| Failure::Protocol)?;
		let bytes = self
			.request_limited(
				Method::PATCH,
				"/users/@me/settings-proto/1",
				Some(serde_json::json!({"settings":patch,"required_data_version":current.version})),
				MAX_SETTINGS_RESPONSE,
			)
			.await?;
		match activity_sharing::decode_response(&bytes) {
			Ok(saved) if saved.afk_timeout == Some(secs) => Ok(()),
			_ => Err(UNCONFIRMED),
		}
	}

	/// Writes the account status Discord restores on the next sign-in. Same value is not patched again.
	pub async fn set_account_presence(&self, presence: &model::OwnPresence) -> Result<(), Failure> {
		if !presence.valid() {
			return Err(Failure::Protocol);
		}
		let current = self.read_settings(false).await?;
		let existing =
			activity_sharing::account_presence(&current).map_err(|_| Failure::Protocol)?;
		if existing.status == presence.status
			&& existing.custom_status == presence.custom_status
			&& existing.expires_at_ms == presence.expires_at_ms
			&& existing.status_expires_at_ms == presence.status_expires_at_ms
		{
			return Ok(());
		}
		let patch = activity_sharing::encode_account_presence(&current, presence)
			.map_err(|_| Failure::Protocol)?;
		let bytes = self
			.request_limited(
				Method::PATCH,
				"/users/@me/settings-proto/1",
				Some(serde_json::json!({"settings":patch,"required_data_version":current.version})),
				MAX_SETTINGS_RESPONSE,
			)
			.await?;
		let saved = activity_sharing::decode_response(&bytes).map_err(|_| {
			Failure::ProtocolAt("Discord status was not confirmed; refresh before retrying")
		})?;
		let confirmed = activity_sharing::account_presence(&saved).map_err(|_| {
			Failure::ProtocolAt("Discord status was not confirmed; refresh before retrying")
		})?;
		if confirmed.status != presence.status
			|| confirmed.custom_status != presence.custom_status
			|| confirmed.status_expires_at_ms != presence.status_expires_at_ms
		{
			return Err(Failure::ProtocolAt(
				"Discord status was not confirmed; refresh before retrying",
			));
		}
		Ok(())
	}
}

fn status_from(settings: Settings) -> Result<(model::OwnPresence, Option<u32>), Failure> {
	let presence = activity_sharing::account_presence(&settings).map_err(|_| {
		Failure::ProtocolAt("Discord status settings are unavailable or unsupported")
	})?;
	Ok((presence, settings.afk_timeout))
}

#[cfg(test)]
mod tests {
	use super::*;
	use client_core::auth::SessionSecret;
	use std::{sync::Arc, time::Duration};
	use tokio::{
		io::{AsyncReadExt, AsyncWriteExt},
		net::TcpListener,
	};

	#[tokio::test]
	async fn presence_reads_fresh_and_never_retries_unconfirmed_writes() {
		tokio::time::timeout(Duration::from_secs(10), async {
			let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
			let mut api = DiscordApi::new(Arc::new(
				SessionSecret::from_owner_input("SYNTHETIC_ACTIVITY_SETTINGS".into()).unwrap(),
			))
			.unwrap();
			api.base = format!("http://{}", listener.local_addr().unwrap());
			let idle = r#"{"settings":"CgIYB1oLCgUKA2RuZBoCCAA="}"#;
			let updated = r#"{"settings":"CgIYCFoMCgQKAmlkbGICCAI="}"#;
			let server = tokio::spawn(async move {
				for (method, body) in [
					("GET", idle),
					("GET", idle),
					(
						"PATCH",
						r#"{"settings":"CgIYCFoLCgUKA2RuZBoCCAA=","out_of_date":true}"#,
					),
					("GET", idle),
					("PATCH", updated),
				] {
					let (mut socket, _) = listener.accept().await.unwrap();
					let mut request = Vec::new();
					let header_end = loop {
						let mut bytes = [0; 1024];
						let count = socket.read(&mut bytes).await.unwrap();
						assert!(count > 0);
						request.extend_from_slice(&bytes[..count]);
						assert!(request.len() < 4096);
						if let Some(end) = request.windows(4).position(|v| v == b"\r\n\r\n") {
							break end + 4;
						}
					};
					let headers = std::str::from_utf8(&request[..header_end]).unwrap();
					assert!(headers.starts_with(&format!(
						"{method} /users/@me/settings-proto/1 HTTP/1.1\r\n"
					)));
					let length: usize = headers
						.lines()
						.find_map(|line| {
							line.to_ascii_lowercase()
								.strip_prefix("content-length: ")
								.and_then(|v| v.parse().ok())
						})
						.unwrap_or_default();
					assert!(length < 1024);
					while request.len() < header_end + length {
						let mut bytes = [0; 1024];
						let count = socket.read(&mut bytes).await.unwrap();
						assert!(count > 0);
						request.extend_from_slice(&bytes[..count]);
					}
					socket
						.write_all(
							format!(
								"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
								body.len()
							)
							.as_bytes(),
						)
						.await
						.unwrap();
				}
			});
			assert_eq!(
				api.account_presence().await.unwrap().status,
				model::PresenceStatus::DoNotDisturb
			);
			let target = model::OwnPresence {
				status: model::PresenceStatus::Online,
				custom_status: String::new(),
				expires_at_ms: None,
				status_expires_at_ms: None,
			};
			assert!(api.set_account_presence(&target).await.is_err());
			let confirmed = model::OwnPresence {
				status: model::PresenceStatus::Idle,
				custom_status: String::new(),
				expires_at_ms: None,
				status_expires_at_ms: None,
			};
			assert!(api.set_account_presence(&confirmed).await.is_err());
			server.await.unwrap();
		})
		.await
		.unwrap();
	}
}

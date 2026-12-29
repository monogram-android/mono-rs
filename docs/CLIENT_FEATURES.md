# Client features

| API in `mono_proto_client` | What it exposes |
|---|---|
| `feed` | Channel news, chronological and For You feeds, read positions, reactions, recommendations, translations, sponsored posts, hidden channels, and explicit event reporting |
| `dispatch::{get_forum_topics_filtered, get_forum_topics_by_id_with_metadata}` | Forum topic pages and optional top icon IDs, with query, icon and open/closed filters on the list call |
| `ai_compose` | Set or clear a per-chat style, and fetch drafts without discarding their style |
| `transcription`, `voip_models` | List and download on-device models. VoIP models are stored as served; unpacking and loading them is the caller’s job |
| `bots` | Bot settings, profile widget queries and data, and bot invitations |
| `wallet` | Resale search, on-chain gift sales and offers, Stars withdrawals, wallet transactions and staking |
| `account` | SIM binding diagnostics, not-spam reporting, read metrics and community notification settings |
| `metadata` | Full dialog, peer settings, user/chat, forum and web-page responses for fields not included in the legacy DTOs |

The typed RPC functions take the client handle and a generated request from `mono_proto_client::adapter::protocol::latest::api`. They preserve Telegram's response variants, cursor and hash data instead of flattening them into legacy DTOs. Set the corresponding generated flag for each optional field. For example, to read the current feed settings on a signed-in handle:

```rust
use mono_proto_client::{adapter::protocol::latest::api, feed};

let settings = feed::get_settings(handle, api::FeedGetSettingsRequest {})?;
```

For forum filters, `closed: None` means no filter, while `closed: Some(false)` selects open topics. Keep feed cursors and hashes from the matching query; a not-modified result is not an empty page.

The update drain emits `UpdateEventDto::ProtocolMetadata` for forum topics delivered during difference recovery, channel recovery hints, and unsequenced feed, bot widget and SIM updates. A channel recovery hint is not a new message or an authoritative cursor. Add an arm for `ProtocolMetadata` if you match exhaustively. Older binaries can still read these journal entries as `Ignored`, but will discard the extra payload if they rewrite them.

Wallet operations are explicit calls. The library returns any prepared transaction data as supplied by Telegram and does not sign or broadcast it. Keep transaction verification, approval, signing and broadcasting in the wallet flow. SIM diagnostics and feed analytics are likewise sent only when explicitly requested by the caller.

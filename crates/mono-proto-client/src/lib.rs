pub use mono_proto_media::wallpaper::WallpaperCatalogDto;
pub use mono_proto_messages::instant_view::InstantViewDto;
pub use mono_proto_messages::messages::{
    checklist_creation::ChecklistSendSpec, contact_send::ContactSendSpec,
    location_send::LocationSendSpec, poll_creation::PollSendSpec,
};
pub use mono_proto_messages::notifications::{NotificationDialog, NotificationPeerClass};
pub use mono_proto_runtime::rpc::is_transport_error;
pub use mono_proto_runtime::send_options::SendOptions;
pub mod adapter {
    pub mod protocol {
        pub use mono_proto::LATEST_API_LAYER;
        pub use mono_proto::latest;
    }
    pub mod media {
        pub use mono_proto_media::{location, profile, wallpaper};
    }
    pub mod messages {
        pub use mono_proto_messages::{
            contacts, extras_rpc, instant_view, messages_checklist_creation, messages_contact_send,
            messages_location_send, messages_poll_creation, messages_read_receipts_rpc,
            messages_send_result, notifications, upload_rpc,
        };
    }
    pub mod runtime {
        pub use mono_proto_runtime::{
            api_invoke, auth_rpc, connection, request_control, scheduler, send_options, srp,
            transfer_policy, transfer_window,
        };
    }
    pub mod observability {
        pub use mono_proto_observability::perf;
    }
    pub mod socket {
        pub use mono_proto_socket::{ProxyConfig, ProxyKind, TransportMode};
    }
    pub mod types {
        pub use mono_proto_types::{
            auth_types, collections, dto_types, error, event_types, init_connection, message_types,
            updates_state,
        };
    }
}

pub use mono_proto_types::{
    MtprotoError, collections::CompactString, dto_types::*, event_types::*, message_types::*,
    peers::is_channel_chat_id,
};

pub use auth::{connect, is_authorized, send_auth_code, sign_in};
pub use construct::{create_client, create_encrypted_client};
pub use dispatch::{get_chats, get_history, get_notification_dialog};
pub use feature_rpc::{ai_compose, bots, feed, metadata, wallet};
pub use mono_proto_types::auth::DeviceSessionDto;
pub use updates::start_updates;

pub mod access;
pub mod account;
pub mod admin_log;
pub mod auth;
pub mod bind_temp;
pub mod chat_invites;
pub mod checklists;
pub mod client;
pub mod config;
pub mod construct;
pub mod contacts;
pub mod dispatch;
pub mod drafts;
pub mod extras;
mod feature_rpc;
pub mod forum_management;
pub mod group_management;
pub mod lanes;
pub mod management;
pub mod media_download;
mod media_support;
pub mod membership;
pub mod merge;
mod message_ops;
pub mod mini_apps;
pub mod passkey_mapping;
pub mod passkeys;
pub mod payments;
pub mod persist;
pub mod polls;
pub mod profile_extras;
pub mod registry;
pub mod rich_messages;
pub mod scheduled;
pub mod session;
pub mod session_store;
pub mod shared_folders;
pub mod state;
pub mod stories;
pub mod text_tools;
pub mod transcription;
pub mod updates;
pub mod voip_models;

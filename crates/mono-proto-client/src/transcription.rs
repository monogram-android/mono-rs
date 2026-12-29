//! On-device voice transcription models (`messages.getTranscriptionModels`)
//! and the `speech_to_text` app-config gate.
//!
//! Model documents may be gzip-compressed; they are downloaded as-is and
//! unpacked by the caller.

use std::path::Path;

use mono_proto::latest::api::{
    Document, HelpAppConfig, HelpGetAppConfigRequest, JsonObjectValue, JsonValue,
    MessagesGetTranscriptionModelsRequest, TranscriptionModel, TranscriptionModelConstructor,
    Vector,
};
use mono_proto_media::index::media_ref_from_document;
use mono_proto_media::location::{MediaRef, is_file_reference_error};
use mono_proto_runtime::api_invoke::invoke_api;
use mono_proto_types::MtprotoError;
use mono_proto_types::peers::{vector_boxed_items, vector_items};

use crate::access::{ensure_ready, with_client_mut};
use crate::registry::get_client;
use crate::session::call_with_migrate;

/// One downloadable transcription model. Obtain it from
/// [`get_transcription_models`] and pass it back to
/// [`download_transcription_model`]; the download source is not exposed.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptionModelDto {
    pub languages: Vec<String>,
    pub version: i32,
    pub document_id: i64,
    /// Size of the document as served, before any unpacking by the caller.
    pub size: u64,
    pub mime_type: String,
    pub(crate) media: MediaRef,
    /// `version` the model list was requested with, kept so a file-reference
    /// refresh re-asks for the same library version.
    pub(crate) library_version: i32,
}

fn model_dto(
    model: &TranscriptionModelConstructor,
    library_version: i32,
) -> Option<TranscriptionModelDto> {
    let Document::Document(document) = model.document.as_ref() else {
        return None;
    };
    let size = u64::try_from(document.size).ok().filter(|size| *size > 0)?;
    let mut media = media_ref_from_document(document);
    media.cache_key = format!("transcription:{}:{}", model.version, document.id);
    Some(TranscriptionModelDto {
        languages: vector_items(&model.languages).to_vec(),
        version: model.version,
        document_id: document.id,
        size,
        mime_type: document.mime_type.clone(),
        media,
        library_version,
    })
}

/// Models the server offers for `library_version` of the transcription
/// library. Models without a usable document are skipped.
pub fn get_transcription_models(
    handle: u64,
    library_version: i32,
) -> Result<Vec<TranscriptionModelDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        ensure_ready(state)?;
        call_with_migrate(state, |state| {
            let response: Vector<TranscriptionModel> = invoke_api(
                &mut state.snapshot,
                state.api_id,
                MessagesGetTranscriptionModelsRequest {
                    version: library_version,
                },
            )?;
            Ok(vector_items(&response)
                .iter()
                .filter_map(|model| match model {
                    TranscriptionModel::TranscriptionModel(model) => {
                        model_dto(model, library_version)
                    }
                })
                .collect())
        })
    })
}

fn lane_context(handle: u64) -> Result<(i32, mono_proto_session::Snapshot), MtprotoError> {
    with_client_mut(handle, |state| {
        ensure_ready(state)?;
        Ok((state.api_id, state.snapshot.clone()))
    })
}

/// Download `model` to `dest` through the media lanes and return the number
/// of bytes written. The document is stored exactly as served (it may be
/// gzip-compressed). On a file-reference error the model list is re-fetched
/// once and the same model (by languages and version) is retried with the
/// fresh reference.
pub fn download_transcription_model(
    handle: u64,
    model: &TranscriptionModelDto,
    dest: &Path,
) -> Result<u64, MtprotoError> {
    let _measurement = mono_proto_runtime::download_metrics::scope();
    let client = get_client(handle)?;
    let (api_id, home) = lane_context(handle)?;
    match crate::media_download::download_media_on_lane(
        handle,
        &client,
        &home,
        api_id,
        &model.media,
        dest,
    ) {
        Err(error) if is_file_reference_error(&error) => {
            let refreshed = get_transcription_models(handle, model.library_version)?;
            let fresh = refreshed
                .iter()
                .find(|candidate| {
                    candidate.languages == model.languages && candidate.version == model.version
                })
                .ok_or_else(|| {
                    MtprotoError::Message("transcription model is no longer available".into())
                })?;
            let (api_id, home) = lane_context(handle)?;
            crate::media_download::download_media_on_lane(
                handle,
                &client,
                &home,
                api_id,
                &fresh.media,
                dest,
            )?;
        }
        result => {
            result?;
        }
    }
    std::fs::metadata(dest)
        .map(|metadata| metadata.len())
        .map_err(|error| MtprotoError::Message(format!("transcription model download: {error}")))
}

/// `speech_to_text` value from `help.getAppConfig`
/// (<https://core.telegram.org/api/config>).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpeechToTextGate {
    /// `enabled`, or the key is absent: on-device transcription is available.
    #[default]
    Enabled,
    /// `premium`: available to Premium subscribers only.
    Premium,
    /// `disabled`, or an unrecognized value: not available.
    Disabled,
}

impl SpeechToTextGate {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            None | Some("enabled") => Self::Enabled,
            Some("premium") => Self::Premium,
            // `disabled` and anything unrecognized fail closed.
            Some(_) => Self::Disabled,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Premium => "premium",
            Self::Disabled => "disabled",
        }
    }
}

/// Reads `speech_to_text` from the `help.getAppConfig` object. A missing key
/// means [`SpeechToTextGate::Enabled`]; a present but malformed value fails
/// closed to [`SpeechToTextGate::Disabled`].
pub fn gate_from_app_config(config: &HelpAppConfig) -> SpeechToTextGate {
    let HelpAppConfig::HelpAppConfig(config) = config else {
        return SpeechToTextGate::Enabled;
    };
    let JsonValue::JsonObject(object) = config.config.as_ref() else {
        return SpeechToTextGate::Disabled;
    };
    for entry in vector_boxed_items(&object.value) {
        let JsonObjectValue::JsonObjectValue(entry) = entry;
        if entry.key != "speech_to_text" {
            continue;
        }
        return match entry.value.as_ref() {
            JsonValue::JsonString(value) => SpeechToTextGate::parse(Some(&value.value)),
            _ => SpeechToTextGate::Disabled,
        };
    }
    SpeechToTextGate::Enabled
}

/// Last known Premium status of the signed-in account, for the
/// [`SpeechToTextGate::Premium`] check. This is only refreshed when the
/// self profile is fetched (`get_profile(handle, 0)`) and starts out
/// `false`, so fetch the self profile first if the answer must be current.
/// Unknown handles report `false`.
pub fn is_premium_account(handle: u64) -> bool {
    get_client(handle)
        .map(|client| {
            client
                .policy
                .premium
                .load(std::sync::atomic::Ordering::Relaxed)
        })
        .unwrap_or(false)
}

/// `speech_to_text` gate from `help.getAppConfig`.
pub fn get_speech_to_text_gate(handle: u64) -> Result<SpeechToTextGate, MtprotoError> {
    with_client_mut(handle, |state| {
        ensure_ready(state)?;
        call_with_migrate(state, |state| {
            let config: HelpAppConfig = invoke_api(
                &mut state.snapshot,
                state.api_id,
                HelpGetAppConfigRequest { hash: 0 },
            )?;
            Ok(gate_from_app_config(&config))
        })
    })
}

#[cfg(test)]
#[path = "../tests/unit/transcription_tests.rs"]
mod tests;

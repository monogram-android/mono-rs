//! Discovery and download of on-device VoIP models (`messages.getVoipModels`).
//! Model documents are stored as served; unpacking and execution are up to the caller.

use std::path::Path;

use mono_proto::latest::api::{
    Document, MessagesGetVoipModelsRequest, Vector, VoipModel, VoipModelConstructor,
};
use mono_proto_media::index::media_ref_from_document;
use mono_proto_media::location::{MediaRef, is_file_reference_error};
use mono_proto_runtime::api_invoke::invoke_api;
use mono_proto_types::MtprotoError;
use mono_proto_types::peers::vector_boxed_items;

use crate::access::{ensure_ready, with_client_mut};
use crate::registry::get_client;
use crate::session::call_with_migrate;

/// One downloadable VoIP model. Obtain it from [`get_voip_models`] and pass
/// it to [`download_voip_model`].
#[derive(Clone, Debug, PartialEq)]
pub struct VoipModelDto {
    pub version: i32,
    pub document_id: i64,
    /// Size of the document as served, before any unpacking by the caller.
    pub size: u64,
    pub mime_type: String,
    pub(crate) media: MediaRef,
    // Re-request the catalog for the same library version on reference expiry.
    pub(crate) library_version: i32,
}

fn model_dto(model: &VoipModelConstructor, library_version: i32) -> Option<VoipModelDto> {
    let Document::Document(document) = model.document.as_ref() else {
        return None;
    };
    let size = u64::try_from(document.size).ok().filter(|size| *size > 0)?;
    let mut media = media_ref_from_document(document);
    media.cache_key = format!("voip:{}:{}", model.version, document.id);
    Some(VoipModelDto {
        version: model.version,
        document_id: document.id,
        size,
        mime_type: document.mime_type.clone(),
        media,
        library_version,
    })
}

/// Models the server offers for the requested VoIP `library_version`.
/// Models without a usable document are skipped.
pub fn get_voip_models(
    handle: u64,
    library_version: i32,
) -> Result<Vec<VoipModelDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        ensure_ready(state)?;
        call_with_migrate(state, |state| {
            let response: Vector<Box<VoipModel>> = invoke_api(
                &mut state.snapshot,
                state.api_id,
                MessagesGetVoipModelsRequest {
                    version: library_version,
                },
            )?;
            Ok(vector_boxed_items(&response)
                .filter_map(|VoipModel::VoipModel(model)| model_dto(model, library_version))
                .collect())
        })
    })
}

/// Download `model` to `dest` through the media lanes and return its size in
/// bytes. On a file-reference error, re-fetch the catalog once and retry the
/// same model version with the fresh reference.
pub fn download_voip_model(
    handle: u64,
    model: &VoipModelDto,
    dest: &Path,
) -> Result<u64, MtprotoError> {
    let _measurement = mono_proto_runtime::download_metrics::scope();
    let client = get_client(handle)?;
    let download = |media: &MediaRef| {
        let (api_id, home) = with_client_mut(handle, |state| {
            ensure_ready(state)?;
            Ok((state.api_id, state.snapshot.clone()))
        })?;
        crate::media_download::download_media_on_lane(handle, &client, &home, api_id, media, dest)
    };
    match download(&model.media) {
        Err(error) if is_file_reference_error(&error) => {
            let refreshed = get_voip_models(handle, model.library_version)?;
            let fresh = refreshed
                .iter()
                .find(|candidate| candidate.version == model.version)
                .ok_or_else(|| MtprotoError::Message("VoIP model is no longer available".into()))?;
            download(&fresh.media)?;
        }
        result => {
            result?;
        }
    }
    std::fs::metadata(dest)
        .map(|metadata| metadata.len())
        .map_err(|error| MtprotoError::Message(format!("VoIP model download: {error}")))
}

#[cfg(test)]
#[path = "../tests/unit/voip_models_tests.rs"]
mod tests;

use super::{ArtifactSpec, ModelCatalogEntry, ModelError, ModelPackageSpec};

const SHERPA_RELEASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models";

pub fn model_catalog() -> Vec<ModelCatalogEntry> {
    let spec = omlx_qwen3_asr_spec();
    vec![ModelCatalogEntry {
        display_name: spec.display_name,
        id: spec.id,
        total_bytes: spec.artifacts.iter().map(|item| item.size).sum(),
    }]
}

pub(super) fn model_spec(model_id: &str) -> Result<ModelPackageSpec, ModelError> {
    let spec = omlx_qwen3_asr_spec();
    if spec.id == model_id {
        Ok(spec)
    } else {
        Err(ModelError::UnknownModel(model_id.to_owned()))
    }
}

fn omlx_qwen3_asr_spec() -> ModelPackageSpec {
    ModelPackageSpec {
        artifacts: vec![ArtifactSpec {
            file_name: "silero_vad.onnx".to_owned(),
            sha256: "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6".to_owned(),
            size: 643_854,
            url: format!("{SHERPA_RELEASE}/silero_vad.onnx"),
        }],
        display_name: "oMLX · Qwen3-ASR 1.7B 8-bit".to_owned(),
        id: "mlx-community--Qwen3-ASR-1.7B-8bit".to_owned(),
        revision: "omlx-qwen3-asr-1.7b-8bit-silero-vad-1".to_owned(),
    }
}

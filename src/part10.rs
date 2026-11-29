use std::cmp::Ordering;
use std::collections::BTreeMap;

use dicom_core::header::Header;
use dicom_core::value::PixelFragmentSequence;
use dicom_core::{DataElement, Length, PrimitiveValue, VR};
use dicom_dictionary_std::tags;
use dicom_object::{FileDicomObject, FileMetaTableBuilder, InMemDicomObject};

use crate::codecs::{
    encode_rle_lossless_frame, split_quoted_aware, unquote, TS_DEFLATED_EXPLICIT_VR_LE,
    TS_EXPLICIT_VR_LE, TS_IMPLICIT_VR_LE, TS_RLE_LOSSLESS,
};
use crate::dimse::{IMPL_CLASS_UID, IMPL_VERSION_NAME};

pub const SUPPORTED_WADO_INSTANCE_TRANSFER_SYNTAXES: &[&str] = &[
    TS_EXPLICIT_VR_LE,
    TS_IMPLICIT_VR_LE,
    TS_DEFLATED_EXPLICIT_VR_LE,
    TS_RLE_LOSSLESS,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part10TransferSyntax {
    ExplicitVrLittleEndian,
    ImplicitVrLittleEndian,
    DeflatedExplicitVrLittleEndian,
    RleLossless,
}

impl Part10TransferSyntax {
    pub fn uid(self) -> &'static str {
        match self {
            Self::ExplicitVrLittleEndian => TS_EXPLICIT_VR_LE,
            Self::ImplicitVrLittleEndian => TS_IMPLICIT_VR_LE,
            Self::DeflatedExplicitVrLittleEndian => TS_DEFLATED_EXPLICIT_VR_LE,
            Self::RleLossless => TS_RLE_LOSSLESS,
        }
    }

    pub fn from_uid(uid: &str) -> Option<Self> {
        match uid.trim() {
            TS_EXPLICIT_VR_LE => Some(Self::ExplicitVrLittleEndian),
            TS_IMPLICIT_VR_LE => Some(Self::ImplicitVrLittleEndian),
            TS_DEFLATED_EXPLICIT_VR_LE => Some(Self::DeflatedExplicitVrLittleEndian),
            TS_RLE_LOSSLESS => Some(Self::RleLossless),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstanceReconstructionInput {
    pub sop_class_uid: String,
    pub sop_instance_uid: String,
    pub dicom_json_header: String,
    pub rows: i32,
    pub columns: i32,
    pub samples_per_pixel: i32,
    pub bits_allocated: i32,
    pub frames: Vec<Vec<u8>>,
}

/// Rebuilds a complete DICOM `FileDicomObject` from stored `dicom_json_header` metadata and decoded frame blobs.
pub fn build_dicom_object_from_stored(
    input: &InstanceReconstructionInput,
    syntax: Part10TransferSyntax,
) -> Result<FileDicomObject<InMemDicomObject>, String> {
    let mut obj: InMemDicomObject = dicom_json::from_str(&input.dicom_json_header)
        .map_err(|e| format!("failed parsing stored dicom_json_header: {e}"))?;

    // Group 0002 belongs exclusively in the PS3.10 File Meta Information table.
    obj.retain(|elem| elem.tag().0 != 0x0002);
    obj.remove_element(tags::PIXEL_DATA);

    let sop_class = if !input.sop_class_uid.trim().is_empty() {
        input.sop_class_uid.trim().to_string()
    } else {
        obj.element_opt(tags::SOP_CLASS_UID)
            .ok()
            .flatten()
            .and_then(|e| e.to_str().ok())
            .map(|s| s.trim().trim_end_matches('\0').to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing SOPClassUID for Part-10 reconstruction".to_string())?
    };

    let sop_inst = if !input.sop_instance_uid.trim().is_empty() {
        input.sop_instance_uid.trim().to_string()
    } else {
        obj.element_opt(tags::SOP_INSTANCE_UID)
            .ok()
            .flatten()
            .and_then(|e| e.to_str().ok())
            .map(|s| s.trim().trim_end_matches('\0').to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing SOPInstanceUID for Part-10 reconstruction".to_string())?
    };

    obj.put_element(DataElement::new(
        tags::SOP_CLASS_UID,
        VR::UI,
        PrimitiveValue::from(sop_class.as_str()),
    ));
    obj.put_element(DataElement::new(
        tags::SOP_INSTANCE_UID,
        VR::UI,
        PrimitiveValue::from(sop_inst.as_str()),
    ));

    if input.frames.len() > 1 {
        obj.put_element(DataElement::new(
            tags::NUMBER_OF_FRAMES,
            VR::IS,
            PrimitiveValue::from(input.frames.len().to_string()),
        ));
    }

    if !input.frames.is_empty() {
        let rows = usize::try_from(input.rows)
            .ok()
            .filter(|&r| r > 0)
            .ok_or_else(|| format!("invalid Rows for Part-10 reconstruction: {}", input.rows))?;
        let cols = usize::try_from(input.columns)
            .ok()
            .filter(|&c| c > 0)
            .ok_or_else(|| {
                format!(
                    "invalid Columns for Part-10 reconstruction: {}",
                    input.columns
                )
            })?;
        let spp = usize::try_from(input.samples_per_pixel)
            .ok()
            .filter(|&s| s > 0)
            .ok_or_else(|| {
                format!(
                    "invalid SamplesPerPixel for Part-10 reconstruction: {}",
                    input.samples_per_pixel
                )
            })?;
        let bits = usize::try_from(input.bits_allocated)
            .ok()
            .filter(|&b| b > 0)
            .ok_or_else(|| {
                format!(
                    "invalid BitsAllocated for Part-10 reconstruction: {}",
                    input.bits_allocated
                )
            })?;

        match syntax {
            Part10TransferSyntax::RleLossless => {
                let mut fragments = Vec::with_capacity(input.frames.len());
                for frame in &input.frames {
                    let mut encoded = encode_rle_lossless_frame(frame, rows, cols, spp, bits)?;
                    if encoded.len() % 2 == 1 {
                        encoded.push(0x00);
                    }
                    fragments.push(encoded);
                }
                let mut offset_table = Vec::new();
                if fragments.len() > 1 {
                    offset_table.reserve(fragments.len());
                    let mut offset: u32 = 0;
                    for frag in &fragments {
                        offset_table.push(offset);
                        let item_bytes = u32::try_from(frag.len().saturating_add(8))
                            .map_err(|_| "RLE fragment exceeds u32 offset table".to_string())?;
                        offset = offset
                            .checked_add(item_bytes)
                            .ok_or_else(|| "RLE offset table overflow".to_string())?;
                    }
                }
                obj.put_element(DataElement::new_with_len(
                    tags::PIXEL_DATA,
                    VR::OB,
                    Length::UNDEFINED,
                    PixelFragmentSequence::new(offset_table, fragments),
                ));
            }
            Part10TransferSyntax::ExplicitVrLittleEndian
            | Part10TransferSyntax::ImplicitVrLittleEndian
            | Part10TransferSyntax::DeflatedExplicitVrLittleEndian => {
                let total_bytes: usize = input.frames.iter().map(Vec::len).sum();
                let mut raw_pixels = Vec::with_capacity(total_bytes + 1);
                for frame in &input.frames {
                    raw_pixels.extend_from_slice(frame);
                }
                if raw_pixels.len() % 2 == 1 {
                    raw_pixels.push(0x00);
                }
                if bits > 8 {
                    let word_count = raw_pixels.len() / 2;
                    let mut words = Vec::with_capacity(word_count);
                    for i in 0..word_count {
                        words.push(u16::from_le_bytes([
                            raw_pixels[2 * i],
                            raw_pixels[2 * i + 1],
                        ]));
                    }
                    obj.put_element(DataElement::new(
                        tags::PIXEL_DATA,
                        VR::OW,
                        PrimitiveValue::U16(words.into()),
                    ));
                } else {
                    obj.put_element(DataElement::new(
                        tags::PIXEL_DATA,
                        VR::OB,
                        PrimitiveValue::U8(raw_pixels.into()),
                    ));
                }
            }
        }
    }

    obj.with_meta(
        FileMetaTableBuilder::new()
            .transfer_syntax(syntax.uid())
            .media_storage_sop_class_uid(&sop_class)
            .media_storage_sop_instance_uid(&sop_inst)
            .implementation_class_uid(IMPL_CLASS_UID)
            .implementation_version_name(IMPL_VERSION_NAME),
    )
    .map_err(|e| format!("failed attaching DICOM file meta table: {e}"))
}

/// Encodes a stored DICOM instance into PS3.10 bytes (`128`-byte preamble + `DICM` + Group `0002` + dataset).
pub fn encode_reconstructed_part10(
    input: &InstanceReconstructionInput,
    syntax: Part10TransferSyntax,
) -> Result<Vec<u8>, String> {
    let file_obj = build_dicom_object_from_stored(input, syntax)?;
    let mut out = Vec::new();
    file_obj
        .write_all(&mut out)
        .map_err(|e| format!("failed encoding DICOM Part-10 object: {e}"))?;
    Ok(out)
}

/// Encodes a stored DICOM instance as a raw dataset payload (no Group `0002`) for DIMSE `C-STORE` sub-operations.
pub fn encode_reconstructed_dimse_dataset(
    input: &InstanceReconstructionInput,
    syntax: Part10TransferSyntax,
) -> Result<Vec<u8>, String> {
    let file_obj = build_dicom_object_from_stored(input, syntax)?;
    let mut out = Vec::new();
    file_obj
        .write_dataset(&mut out)
        .map_err(|e| format!("failed encoding DICOM DIMSE dataset: {e}"))?;
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegotiatedInstanceFormat {
    pub syntax: Part10TransferSyntax,
    pub multipart: bool,
    pub part_content_type: String,
}

#[derive(Debug, Clone)]
struct InstanceCandidate {
    q: f32,
    specificity: u8,
    order: usize,
    format: NegotiatedInstanceFormat,
}

fn default_instance_format(multipart: bool) -> NegotiatedInstanceFormat {
    NegotiatedInstanceFormat {
        syntax: Part10TransferSyntax::ExplicitVrLittleEndian,
        multipart,
        part_content_type: format!("application/dicom; transfer-syntax={TS_EXPLICIT_VR_LE}"),
    }
}

fn match_instance_media_range(
    base_type: &str,
    params: &BTreeMap<String, String>,
    force_multipart: bool,
) -> Option<(u8, NegotiatedInstanceFormat)> {
    let (slash_l, slash_r) = base_type.split_once('/')?;
    if slash_l.is_empty() || slash_r.is_empty() || slash_r.contains('/') {
        return None;
    }

    let is_multipart = base_type == "multipart/related";
    let eff_type = if is_multipart {
        params
            .get("type")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "*/*".to_string())
    } else {
        base_type.to_string()
    };

    let ts_param = params.get("transfer-syntax").map(String::as_str);

    let multipart_flag = if is_multipart {
        let valid_type = matches!(
            eff_type.as_str(),
            "application/dicom" | "application/*" | "*/*"
        );
        if !valid_type {
            return None;
        }
        true
    } else if base_type == "application/dicom" {
        if force_multipart {
            return None;
        }
        false
    } else if matches!(base_type, "*/*" | "multipart/*" | "application/*") {
        force_multipart || base_type != "application/*"
    } else {
        return None;
    };

    let (ts_specificity, syntax) = match ts_param {
        Some("*") | None => (0u8, Part10TransferSyntax::ExplicitVrLittleEndian),
        Some(uid) => (2u8, Part10TransferSyntax::from_uid(uid)?),
    };

    let media_specificity = if eff_type == "application/dicom" || base_type == "application/dicom" {
        1u8
    } else {
        0u8
    };

    Some((
        media_specificity + ts_specificity,
        NegotiatedInstanceFormat {
            syntax,
            multipart: multipart_flag,
            part_content_type: format!("application/dicom; transfer-syntax={}", syntax.uid()),
        },
    ))
}

/// Negotiates PS3.18 WADO-RS instance retrieve `Accept` headers (single-part `application/dicom` or `multipart/related`).
pub fn negotiate_wado_instance_accept(
    accept_header: Option<&str>,
    force_multipart: bool,
) -> Result<NegotiatedInstanceFormat, String> {
    let raw = match accept_header.map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => h,
        None => return Ok(default_instance_format(true)),
    };

    let mut candidates = Vec::new();
    for (order, range_str) in split_quoted_aware(raw, ',').into_iter().enumerate() {
        if range_str.is_empty() {
            continue;
        }
        let segments = split_quoted_aware(&range_str, ';');
        let Some(base_raw) = segments.first() else {
            continue;
        };
        let base_type = unquote(base_raw).to_ascii_lowercase();
        if base_type.is_empty() {
            continue;
        }

        let mut q = 1.0f32;
        let mut invalid_q = false;
        let mut params = BTreeMap::new();
        for param_raw in segments.iter().skip(1) {
            if let Some((k, v)) = param_raw.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                let val = unquote(v);
                if key == "q" {
                    match val.parse::<f32>() {
                        Ok(parsed) if (0.0..=1.0).contains(&parsed) => q = parsed,
                        _ => {
                            invalid_q = true;
                            break;
                        }
                    }
                } else if !key.is_empty() {
                    params.insert(key, val);
                }
            }
        }
        if invalid_q || q <= 0.0 {
            continue;
        }

        if let Some((specificity, format)) =
            match_instance_media_range(&base_type, &params, force_multipart)
        {
            candidates.push(InstanceCandidate {
                q,
                specificity,
                order,
                format,
            });
        }
    }

    candidates.sort_by(|a, b| {
        b.q.total_cmp(&a.q)
            .then_with(|| b.specificity.cmp(&a.specificity))
            .then_with(|| a.order.cmp(&b.order))
            .then_with(|| Ordering::Equal)
    });

    candidates.into_iter().next().map(|c| c.format).ok_or_else(|| {
        format!(
            "unsupported Accept header {raw:?} for WADO-RS Part-10 retrieve; supported transfer syntaxes: {}",
            SUPPORTED_WADO_INSTANCE_TRANSFER_SYNTAXES.join(", ")
        )
    })
}

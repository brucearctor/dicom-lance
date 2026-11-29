use std::collections::HashMap;
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use dicom_dictionary_std::tags;
use dicom_object::from_reader;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use crate::deid::DeidConfig;
use crate::dicom_ingest::parse_dicom_instances_with_deid;
use crate::store::DicomLanceStore;

pub const APPLICATION_CONTEXT_UID: &str = "1.2.840.10008.3.1.1.1";
pub const VERIFICATION_SOP_CLASS_UID: &str = "1.2.840.10008.1.1";
pub const IMPL_CLASS_UID: &str = "1.2.826.0.1.3680043.10.5432.0.5";
pub const IMPL_VERSION_NAME: &str = "DICOMLANCE050";

pub const PDU_ASSOCIATE_RQ: u8 = 0x01;
pub const PDU_ASSOCIATE_AC: u8 = 0x02;
pub const PDU_ASSOCIATE_RJ: u8 = 0x03;
pub const PDU_P_DATA_TF: u8 = 0x04;
pub const PDU_RELEASE_RQ: u8 = 0x05;
pub const PDU_RELEASE_RP: u8 = 0x06;
pub const PDU_ABORT: u8 = 0x07;

pub const CMD_C_STORE_RQ: u16 = 0x0001;
pub const CMD_C_STORE_RSP: u16 = 0x8001;
pub const CMD_C_ECHO_RQ: u16 = 0x0030;
pub const CMD_C_ECHO_RSP: u16 = 0x8030;

pub const DIMSE_NO_DATASET: u16 = 0x0101;
pub const DIMSE_DATASET_PRESENT: u16 = 0x0000;
pub const DIMSE_STATUS_SUCCESS: u16 = 0x0000;
pub const DIMSE_STATUS_PROCESSING_FAILURE: u16 = 0xC000;
pub const DIMSE_STATUS_REFUSED_UNSUPPORTED: u16 = 0x0122;

pub const SUPPORTED_DIMSE_TRANSFER_SYNTAXES: &[&str] = &[
    "1.2.840.10008.1.2.1",    // Explicit VR Little Endian
    "1.2.840.10008.1.2",      // Implicit VR Little Endian
    "1.2.840.10008.1.2.5",    // RLE Lossless
    "1.2.840.10008.1.2.4.50", // JPEG Baseline
    "1.2.840.10008.1.2.4.51", // JPEG Extended
    "1.2.840.10008.1.2.4.57", // JPEG Lossless
    "1.2.840.10008.1.2.4.70", // JPEG Lossless First-Order
    "1.2.840.10008.1.2.4.90", // JPEG 2000 Lossless
    "1.2.840.10008.1.2.4.91", // JPEG 2000
    "1.2.840.10008.1.2.4.92", // JPEG 2000 Part 2 Multi-Component Lossless
    "1.2.840.10008.1.2.4.93", // JPEG 2000 Part 2 Multi-Component
    "1.2.840.10008.1.2.4.201", // HTJ2K Lossless
    "1.2.840.10008.1.2.4.202", // HTJ2K Lossless RPCL
    "1.2.840.10008.1.2.4.203", // HTJ2K
    "1.2.840.10008.1.2.1.99",  // Deflated Explicit VR Little Endian
    "1.2.840.10008.1.2.4.110", // JPEG XL Lossless
    "1.2.840.10008.1.2.4.111", // JPEG XL JPEG Recompression
    "1.2.840.10008.1.2.4.112", // JPEG XL
];

#[derive(Debug, Clone)]
pub struct DimseConfig {
    pub ae_title: String,
    pub strict_ae_title: bool,
    pub max_pdu_length: u32,
    pub max_dataset_bytes: usize,
    pub max_concurrent_associations: usize,
    pub io_timeout: Duration,
    pub deid: DeidConfig,
}

impl Default for DimseConfig {
    fn default() -> Self {
        Self {
            ae_title: "DICOMLANCE".to_string(),
            strict_ae_title: false,
            max_pdu_length: 65_536,
            max_dataset_bytes: 256 * 1024 * 1024,
            max_concurrent_associations: 16,
            io_timeout: Duration::from_secs(60),
            deid: DeidConfig::default(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DimseError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("association rejected (result={result}, source={diag_source}, reason={reason})")]
    Rejected {
        result: u8,
        diag_source: u8,
        reason: u8,
    },
    #[error("association aborted by peer")]
    Aborted,
    #[error("dataset exceeds max size limit ({0} bytes)")]
    DatasetTooLarge(usize),
    #[error("association operation timed out")]
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPdu {
    pub pdu_type: u8,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedContext {
    pub id: u8,
    pub abstract_syntax: String,
    pub transfer_syntaxes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedContext {
    pub id: u8,
    pub result: u8,
    pub transfer_syntax: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssociateRq {
    pub protocol_version: u16,
    pub called_ae: String,
    pub calling_ae: String,
    pub application_context: String,
    pub presentation_contexts: Vec<ProposedContext>,
    pub max_pdu_length: u32,
    pub impl_class_uid: Option<String>,
    pub impl_version_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssociateAc {
    pub protocol_version: u16,
    pub called_ae: String,
    pub calling_ae: String,
    pub application_context: String,
    pub presentation_contexts: Vec<AcceptedContext>,
    pub max_pdu_length: u32,
    pub impl_class_uid: Option<String>,
    pub impl_version_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdvItem {
    pub pc_id: u8,
    pub is_command: bool,
    pub is_last: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DimseCommand {
    pub affected_sop_class_uid: String,
    pub command_field: u16,
    pub message_id: Option<u16>,
    pub message_id_being_responded_to: Option<u16>,
    pub priority: Option<u16>,
    pub data_set_type: u16,
    pub status: Option<u16>,
    pub affected_sop_instance_uid: Option<String>,
}

/// Validates a DICOM AE Title (`1..=16` printable ASCII characters, trimmed).
pub fn validate_ae_title(raw: &str) -> Result<String, DimseError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 16 {
        return Err(DimseError::Protocol(format!(
            "AE title {raw:?} must be 1..=16 non-empty ASCII characters"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| (0x20..=0x7E).contains(&b) && b != b'\\')
    {
        return Err(DimseError::Protocol(format!(
            "AE title {raw:?} contains invalid characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn encode_ae_padded(ae: &str) -> [u8; 16] {
    let mut buf = [b' '; 16];
    let trimmed = ae.trim();
    let bytes = trimmed.as_bytes();
    let n = bytes.len().min(16);
    buf[..n].copy_from_slice(&bytes[..n]);
    buf
}

fn decode_ae_padded(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_string()
}

fn decode_uid_trimmed(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace())
        .to_string()
}

fn pad_even_uid(uid: &str) -> Vec<u8> {
    let mut b = uid.as_bytes().to_vec();
    if b.len() % 2 == 1 {
        b.push(0x00);
    }
    b
}

fn pad_even_sh(val: &str) -> Vec<u8> {
    let mut b = val.as_bytes().to_vec();
    if b.len() % 2 == 1 {
        b.push(b' ');
    }
    b
}

fn write_be_item(out: &mut Vec<u8>, item_type: u8, payload: &[u8]) -> Result<(), DimseError> {
    let len = u16::try_from(payload.len())
        .map_err(|_| DimseError::Protocol("item payload exceeds u16 length".to_string()))?;
    out.push(item_type);
    out.push(0x00);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

/// Returns true for Verification (`C-ECHO`) and standard DICOM Storage SOP classes.
pub fn is_supported_abstract_syntax(uid: &str) -> bool {
    uid == VERIFICATION_SOP_CLASS_UID || uid.starts_with("1.2.840.10008.5.1.4.1.1.")
}

/// Selects accepted abstract and transfer syntaxes from an `A-ASSOCIATE-RQ` presentation context list.
pub fn negotiate_presentation_contexts(proposed: &[ProposedContext]) -> Vec<AcceptedContext> {
    proposed
        .iter()
        .map(|pc| {
            if !is_supported_abstract_syntax(&pc.abstract_syntax) {
                return AcceptedContext {
                    id: pc.id,
                    result: 3, // abstract-syntax-not-supported
                    transfer_syntax: None,
                };
            }
            for &pref in SUPPORTED_DIMSE_TRANSFER_SYNTAXES {
                if pc.transfer_syntaxes.iter().any(|ts| ts == pref) {
                    return AcceptedContext {
                        id: pc.id,
                        result: 0, // acceptance
                        transfer_syntax: Some(pref.to_string()),
                    };
                }
            }
            AcceptedContext {
                id: pc.id,
                result: 4, // transfer-syntaxes-not-supported
                transfer_syntax: None,
            }
        })
        .collect()
}

pub async fn read_pdu<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_payload_bytes: usize,
) -> Result<RawPdu, DimseError> {
    let mut hdr = [0u8; 6];
    reader.read_exact(&mut hdr).await?;
    let pdu_type = hdr[0];
    let len = u32::from_be_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
    if len > max_payload_bytes {
        return Err(DimseError::DatasetTooLarge(len));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Ok(RawPdu { pdu_type, payload })
}

pub async fn write_pdu<W: AsyncWrite + Unpin>(
    writer: &mut W,
    pdu_type: u8,
    payload: &[u8],
) -> Result<(), DimseError> {
    let len = u32::try_from(payload.len())
        .map_err(|_| DimseError::Protocol("PDU exceeds u32 length".to_string()))?;
    let mut hdr = [0u8; 6];
    hdr[0] = pdu_type;
    hdr[2..6].copy_from_slice(&len.to_be_bytes());
    writer.write_all(&hdr).await?;
    writer.write_all(payload).await?;
    writer.flush().await?;
    Ok(())
}

pub fn parse_associate_rq(payload: &[u8]) -> Result<AssociateRq, DimseError> {
    if payload.len() < 68 {
        return Err(DimseError::Protocol(format!(
            "A-ASSOCIATE-RQ too short ({} < 68 bytes)",
            payload.len()
        )));
    }
    let protocol_version = u16::from_be_bytes([payload[0], payload[1]]);
    let called_ae = decode_ae_padded(&payload[4..20]);
    let calling_ae = decode_ae_padded(&payload[20..36]);

    let mut application_context = String::new();
    let mut presentation_contexts = Vec::new();
    let mut max_pdu_length = 16_384u32;
    let mut impl_class_uid = None;
    let mut impl_version_name = None;

    let mut pos = 68usize;
    while pos + 4 <= payload.len() {
        let item_type = payload[pos];
        let item_len = u16::from_be_bytes([payload[pos + 2], payload[pos + 3]]) as usize;
        pos += 4;
        if pos + item_len > payload.len() {
            return Err(DimseError::Protocol(
                "truncated variable item in A-ASSOCIATE-RQ".to_string(),
            ));
        }
        let body = &payload[pos..pos + item_len];
        pos += item_len;

        match item_type {
            0x10 => {
                application_context = decode_uid_trimmed(body);
            }
            0x20 => {
                if body.len() < 4 {
                    return Err(DimseError::Protocol(
                        "truncated presentation context item in A-ASSOCIATE-RQ".to_string(),
                    ));
                }
                let id = body[0];
                let mut abstract_syntax = String::new();
                let mut transfer_syntaxes = Vec::new();
                let mut sub = 4usize;
                while sub + 4 <= body.len() {
                    let sub_type = body[sub];
                    let sub_len = u16::from_be_bytes([body[sub + 2], body[sub + 3]]) as usize;
                    sub += 4;
                    if sub + sub_len > body.len() {
                        return Err(DimseError::Protocol(
                            "truncated sub-item in presentation context".to_string(),
                        ));
                    }
                    let sub_val = &body[sub..sub + sub_len];
                    sub += sub_len;
                    match sub_type {
                        0x30 => abstract_syntax = decode_uid_trimmed(sub_val),
                        0x40 => transfer_syntaxes.push(decode_uid_trimmed(sub_val)),
                        _ => {}
                    }
                }
                presentation_contexts.push(ProposedContext {
                    id,
                    abstract_syntax,
                    transfer_syntaxes,
                });
            }
            0x50 => {
                let mut sub = 0usize;
                while sub + 4 <= body.len() {
                    let sub_type = body[sub];
                    let sub_len = u16::from_be_bytes([body[sub + 2], body[sub + 3]]) as usize;
                    sub += 4;
                    if sub + sub_len > body.len() {
                        return Err(DimseError::Protocol(
                            "truncated user-info sub-item in A-ASSOCIATE-RQ".to_string(),
                        ));
                    }
                    let sub_val = &body[sub..sub + sub_len];
                    sub += sub_len;
                    match sub_type {
                        0x51 if sub_val.len() >= 4 => {
                            max_pdu_length =
                                u32::from_be_bytes([sub_val[0], sub_val[1], sub_val[2], sub_val[3]]);
                        }
                        0x52 => impl_class_uid = Some(decode_uid_trimmed(sub_val)),
                        0x55 => impl_version_name = Some(decode_uid_trimmed(sub_val)),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    Ok(AssociateRq {
        protocol_version,
        called_ae,
        calling_ae,
        application_context,
        presentation_contexts,
        max_pdu_length,
        impl_class_uid,
        impl_version_name,
    })
}

pub fn encode_associate_rq(rq: &AssociateRq) -> Result<Vec<u8>, DimseError> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(&rq.protocol_version.to_be_bytes());
    out.extend_from_slice(&[0x00, 0x00]);
    out.extend_from_slice(&encode_ae_padded(&rq.called_ae));
    out.extend_from_slice(&encode_ae_padded(&rq.calling_ae));
    out.extend_from_slice(&[0u8; 32]);

    let app_ctx = if rq.application_context.is_empty() {
        APPLICATION_CONTEXT_UID
    } else {
        rq.application_context.as_str()
    };
    write_be_item(&mut out, 0x10, app_ctx.as_bytes())?;

    for pc in &rq.presentation_contexts {
        let mut pc_buf = Vec::new();
        pc_buf.extend_from_slice(&[pc.id, 0x00, 0x00, 0x00]);
        write_be_item(&mut pc_buf, 0x30, pc.abstract_syntax.as_bytes())?;
        for ts in &pc.transfer_syntaxes {
            write_be_item(&mut pc_buf, 0x40, ts.as_bytes())?;
        }
        write_be_item(&mut out, 0x20, &pc_buf)?;
    }

    let mut ui_buf = Vec::new();
    write_be_item(&mut ui_buf, 0x51, &rq.max_pdu_length.to_be_bytes())?;
    if let Some(uid) = &rq.impl_class_uid {
        write_be_item(&mut ui_buf, 0x52, uid.as_bytes())?;
    }
    if let Some(ver) = &rq.impl_version_name {
        write_be_item(&mut ui_buf, 0x55, ver.as_bytes())?;
    }
    write_be_item(&mut out, 0x50, &ui_buf)?;
    Ok(out)
}

pub fn encode_associate_ac(ac: &AssociateAc) -> Result<Vec<u8>, DimseError> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(&ac.protocol_version.to_be_bytes());
    out.extend_from_slice(&[0x00, 0x00]);
    out.extend_from_slice(&encode_ae_padded(&ac.called_ae));
    out.extend_from_slice(&encode_ae_padded(&ac.calling_ae));
    out.extend_from_slice(&[0u8; 32]);

    let app_ctx = if ac.application_context.is_empty() {
        APPLICATION_CONTEXT_UID
    } else {
        ac.application_context.as_str()
    };
    write_be_item(&mut out, 0x10, app_ctx.as_bytes())?;

    for pc in &ac.presentation_contexts {
        let mut pc_buf = Vec::new();
        pc_buf.extend_from_slice(&[pc.id, 0x00, pc.result, 0x00]);
        if let Some(ts) = &pc.transfer_syntax {
            write_be_item(&mut pc_buf, 0x40, ts.as_bytes())?;
        }
        write_be_item(&mut out, 0x21, &pc_buf)?;
    }

    let mut ui_buf = Vec::new();
    write_be_item(&mut ui_buf, 0x51, &ac.max_pdu_length.to_be_bytes())?;
    if let Some(uid) = &ac.impl_class_uid {
        write_be_item(&mut ui_buf, 0x52, uid.as_bytes())?;
    }
    if let Some(ver) = &ac.impl_version_name {
        write_be_item(&mut ui_buf, 0x55, ver.as_bytes())?;
    }
    write_be_item(&mut out, 0x50, &ui_buf)?;
    Ok(out)
}

pub fn parse_associate_ac(payload: &[u8]) -> Result<AssociateAc, DimseError> {
    if payload.len() < 68 {
        return Err(DimseError::Protocol(format!(
            "A-ASSOCIATE-AC too short ({} < 68 bytes)",
            payload.len()
        )));
    }
    let protocol_version = u16::from_be_bytes([payload[0], payload[1]]);
    let called_ae = decode_ae_padded(&payload[4..20]);
    let calling_ae = decode_ae_padded(&payload[20..36]);

    let mut application_context = String::new();
    let mut presentation_contexts = Vec::new();
    let mut max_pdu_length = 16_384u32;
    let mut impl_class_uid = None;
    let mut impl_version_name = None;

    let mut pos = 68usize;
    while pos + 4 <= payload.len() {
        let item_type = payload[pos];
        let item_len = u16::from_be_bytes([payload[pos + 2], payload[pos + 3]]) as usize;
        pos += 4;
        if pos + item_len > payload.len() {
            return Err(DimseError::Protocol(
                "truncated variable item in A-ASSOCIATE-AC".to_string(),
            ));
        }
        let body = &payload[pos..pos + item_len];
        pos += item_len;

        match item_type {
            0x10 => application_context = decode_uid_trimmed(body),
            0x21 => {
                if body.len() < 4 {
                    return Err(DimseError::Protocol(
                        "truncated presentation context in A-ASSOCIATE-AC".to_string(),
                    ));
                }
                let id = body[0];
                let result = body[2];
                let mut transfer_syntax = None;
                let mut sub = 4usize;
                while sub + 4 <= body.len() {
                    let sub_type = body[sub];
                    let sub_len = u16::from_be_bytes([body[sub + 2], body[sub + 3]]) as usize;
                    sub += 4;
                    if sub + sub_len > body.len() {
                        return Err(DimseError::Protocol(
                            "truncated sub-item in A-ASSOCIATE-AC".to_string(),
                        ));
                    }
                    let sub_val = &body[sub..sub + sub_len];
                    sub += sub_len;
                    if sub_type == 0x40 {
                        transfer_syntax = Some(decode_uid_trimmed(sub_val));
                    }
                }
                presentation_contexts.push(AcceptedContext {
                    id,
                    result,
                    transfer_syntax,
                });
            }
            0x50 => {
                let mut sub = 0usize;
                while sub + 4 <= body.len() {
                    let sub_type = body[sub];
                    let sub_len = u16::from_be_bytes([body[sub + 2], body[sub + 3]]) as usize;
                    sub += 4;
                    if sub + sub_len > body.len() {
                        return Err(DimseError::Protocol(
                            "truncated user-info sub-item in A-ASSOCIATE-AC".to_string(),
                        ));
                    }
                    let sub_val = &body[sub..sub + sub_len];
                    sub += sub_len;
                    match sub_type {
                        0x51 if sub_val.len() >= 4 => {
                            max_pdu_length =
                                u32::from_be_bytes([sub_val[0], sub_val[1], sub_val[2], sub_val[3]]);
                        }
                        0x52 => impl_class_uid = Some(decode_uid_trimmed(sub_val)),
                        0x55 => impl_version_name = Some(decode_uid_trimmed(sub_val)),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    Ok(AssociateAc {
        protocol_version,
        called_ae,
        calling_ae,
        application_context,
        presentation_contexts,
        max_pdu_length,
        impl_class_uid,
        impl_version_name,
    })
}

pub fn encode_associate_rj(result: u8, source: u8, reason: u8) -> [u8; 4] {
    [0x00, result, source, reason]
}

pub fn decode_p_data_pdvs(payload: &[u8]) -> Result<Vec<PdvItem>, DimseError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < payload.len() {
        if pos + 4 > payload.len() {
            return Err(DimseError::Protocol("truncated PDV length".to_string()));
        }
        let pdv_len = u32::from_be_bytes([
            payload[pos],
            payload[pos + 1],
            payload[pos + 2],
            payload[pos + 3],
        ]) as usize;
        pos += 4;
        if pdv_len < 2 || pos + pdv_len > payload.len() {
            return Err(DimseError::Protocol(format!(
                "invalid PDV length {pdv_len}"
            )));
        }
        let pc_id = payload[pos];
        let hdr = payload[pos + 1];
        let data = payload[pos + 2..pos + pdv_len].to_vec();
        pos += pdv_len;
        out.push(PdvItem {
            pc_id,
            is_command: (hdr & 0x01) != 0,
            is_last: (hdr & 0x02) != 0,
            data,
        });
    }
    Ok(out)
}

pub fn encode_p_data_pdv(pc_id: u8, is_command: bool, is_last: bool, data: &[u8]) -> Result<Vec<u8>, DimseError> {
    let pdv_len = u32::try_from(data.len().saturating_add(2))
        .map_err(|_| DimseError::Protocol("PDV exceeds u32 length".to_string()))?;
    let mut hdr: u8 = 0;
    if is_command {
        hdr |= 0x01;
    }
    if is_last {
        hdr |= 0x02;
    }
    let mut out = Vec::with_capacity(6 + data.len());
    out.extend_from_slice(&pdv_len.to_be_bytes());
    out.push(pc_id);
    out.push(hdr);
    out.extend_from_slice(data);
    Ok(out)
}

async fn write_pdata_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    pc_id: u8,
    is_command: bool,
    data: &[u8],
    peer_max_pdu: u32,
) -> Result<(), DimseError> {
    let max_pdu = if peer_max_pdu == 0 {
        65_536usize
    } else {
        (peer_max_pdu as usize).max(1024)
    };
    let max_chunk = max_pdu.saturating_sub(6).max(256);
    if data.is_empty() {
        let pdv = encode_p_data_pdv(pc_id, is_command, true, &[])?;
        return write_pdu(writer, PDU_P_DATA_TF, &pdv).await;
    }
    let mut offset = 0usize;
    while offset < data.len() {
        let end = (offset + max_chunk).min(data.len());
        let is_last = end == data.len();
        let pdv = encode_p_data_pdv(pc_id, is_command, is_last, &data[offset..end])?;
        write_pdu(writer, PDU_P_DATA_TF, &pdv).await?;
        offset = end;
    }
    Ok(())
}

/// Parses an Implicit VR Little Endian Group `0000` DIMSE-C command dataset.
pub fn parse_dimse_command(bytes: &[u8]) -> Result<DimseCommand, DimseError> {
    let mut affected_sop_class_uid = None;
    let mut command_field = None;
    let mut message_id = None;
    let mut message_id_being_responded_to = None;
    let mut priority = None;
    let mut data_set_type = DIMSE_NO_DATASET;
    let mut status = None;
    let mut affected_sop_instance_uid = None;

    let mut pos = 0usize;
    while pos + 8 <= bytes.len() {
        let group = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
        let elem = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
        let len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        if len == 0xffff_ffff || pos + len > bytes.len() {
            return Err(DimseError::Protocol(format!(
                "invalid DIMSE command element ({group:04X},{elem:04X}) len={len}"
            )));
        }
        let val = &bytes[pos..pos + len];
        pos += len;
        if group != 0x0000 {
            continue;
        }
        let read_u16 = || -> Option<u16> {
            (val.len() >= 2).then(|| u16::from_le_bytes([val[0], val[1]]))
        };
        match elem {
            0x0002 => affected_sop_class_uid = Some(decode_uid_trimmed(val)),
            0x0100 => command_field = read_u16(),
            0x0110 => message_id = read_u16(),
            0x0120 => message_id_being_responded_to = read_u16(),
            0x0700 => priority = read_u16(),
            0x0800 => {
                if let Some(v) = read_u16() {
                    data_set_type = v;
                }
            }
            0x0900 => status = read_u16(),
            0x1000 => affected_sop_instance_uid = Some(decode_uid_trimmed(val)),
            _ => {}
        }
    }

    let affected_sop_class_uid = affected_sop_class_uid
        .ok_or_else(|| DimseError::Protocol("missing (0000,0002) AffectedSOPClassUID".to_string()))?;
    let command_field = command_field
        .ok_or_else(|| DimseError::Protocol("missing (0000,0100) CommandField".to_string()))?;

    Ok(DimseCommand {
        affected_sop_class_uid,
        command_field,
        message_id,
        message_id_being_responded_to,
        priority,
        data_set_type,
        status,
        affected_sop_instance_uid,
    })
}

fn push_cmd_elem(out: &mut Vec<u8>, elem: u16, val: &[u8]) {
    out.extend_from_slice(&0x0000u16.to_le_bytes());
    out.extend_from_slice(&elem.to_le_bytes());
    out.extend_from_slice(&(val.len() as u32).to_le_bytes());
    out.extend_from_slice(val);
}

/// Encodes a Group `0000` DIMSE-C command dataset in Implicit VR Little Endian with exact CommandGroupLength.
pub fn encode_dimse_command(cmd: &DimseCommand) -> Vec<u8> {
    let mut body = Vec::with_capacity(128);
    push_cmd_elem(&mut body, 0x0002, &pad_even_uid(&cmd.affected_sop_class_uid));
    push_cmd_elem(&mut body, 0x0100, &cmd.command_field.to_le_bytes());
    if let Some(id) = cmd.message_id {
        push_cmd_elem(&mut body, 0x0110, &id.to_le_bytes());
    }
    if let Some(resp_id) = cmd.message_id_being_responded_to {
        push_cmd_elem(&mut body, 0x0120, &resp_id.to_le_bytes());
    }
    if let Some(prio) = cmd.priority {
        push_cmd_elem(&mut body, 0x0700, &prio.to_le_bytes());
    }
    push_cmd_elem(&mut body, 0x0800, &cmd.data_set_type.to_le_bytes());
    if let Some(st) = cmd.status {
        push_cmd_elem(&mut body, 0x0900, &st.to_le_bytes());
    }
    if let Some(ref sop_inst) = cmd.affected_sop_instance_uid {
        push_cmd_elem(&mut body, 0x1000, &pad_even_uid(sop_inst));
    }

    let mut out = Vec::with_capacity(12 + body.len());
    push_cmd_elem(&mut out, 0x0000, &(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn push_meta_short(out: &mut Vec<u8>, elem: u16, vr: &[u8; 2], val: &[u8]) {
    out.extend_from_slice(&0x0002u16.to_le_bytes());
    out.extend_from_slice(&elem.to_le_bytes());
    out.extend_from_slice(vr);
    out.extend_from_slice(&(val.len() as u16).to_le_bytes());
    out.extend_from_slice(val);
}

fn push_meta_ob(out: &mut Vec<u8>, elem: u16, val: &[u8]) {
    out.extend_from_slice(&0x0002u16.to_le_bytes());
    out.extend_from_slice(&elem.to_le_bytes());
    out.extend_from_slice(b"OB\x00\x00");
    out.extend_from_slice(&(val.len() as u32).to_le_bytes());
    out.extend_from_slice(val);
}

/// Wraps a raw DIMSE dataset payload in a valid DICOM PS3.10 header (`128` zero preamble + `DICM` + Group `0002`).
pub fn build_part10_from_dimse_dataset(
    sop_class_uid: &str,
    sop_instance_uid: &str,
    transfer_syntax_uid: &str,
    dataset_bytes: &[u8],
) -> Vec<u8> {
    let mut meta_body = Vec::with_capacity(192);
    push_meta_ob(&mut meta_body, 0x0001, &[0x00, 0x01]);
    push_meta_short(&mut meta_body, 0x0002, b"UI", &pad_even_uid(sop_class_uid));
    push_meta_short(&mut meta_body, 0x0003, b"UI", &pad_even_uid(sop_instance_uid));
    push_meta_short(&mut meta_body, 0x0010, b"UI", &pad_even_uid(transfer_syntax_uid));
    push_meta_short(&mut meta_body, 0x0012, b"UI", &pad_even_uid(IMPL_CLASS_UID));
    push_meta_short(&mut meta_body, 0x0013, b"SH", &pad_even_sh(IMPL_VERSION_NAME));

    let mut out = Vec::with_capacity(132 + 12 + meta_body.len() + dataset_bytes.len());
    out.resize(128, 0);
    out.extend_from_slice(b"DICM");
    push_meta_short(
        &mut out,
        0x0000,
        b"UL",
        &(meta_body.len() as u32).to_le_bytes(),
    );
    out.extend_from_slice(&meta_body);
    out.extend_from_slice(dataset_bytes);
    out
}

fn is_explicit_4byte_vr(vr: &[u8]) -> bool {
    matches!(
        vr,
        b"OB" | b"OW" | b"OD" | b"OF" | b"OL" | b"OV" | b"SQ" | b"SV" | b"UC" | b"UN" | b"UR" | b"UT" | b"UV"
    )
}

/// Extracts `(sop_class_uid, sop_instance_uid, transfer_syntax_uid, raw_dataset_bytes)` from DICOM Part-10 bytes.
pub fn extract_dimse_dataset_from_part10(
    part10_bytes: &[u8],
) -> Result<(String, String, String, Vec<u8>), DimseError> {
    if part10_bytes.len() < 132 || &part10_bytes[128..132] != b"DICM" {
        return Err(DimseError::Protocol(
            "input is not a DICOM Part-10 object (missing DICM preamble)".to_string(),
        ));
    }

    let mut pos = 132usize;
    let mut sop_class = None;
    let mut sop_inst = None;
    let mut ts_uid = None;

    while pos + 8 <= part10_bytes.len() {
        let group = u16::from_le_bytes([part10_bytes[pos], part10_bytes[pos + 1]]);
        if group != 0x0002 {
            break;
        }
        let elem = u16::from_le_bytes([part10_bytes[pos + 2], part10_bytes[pos + 3]]);
        let vr = &part10_bytes[pos + 4..pos + 6];
        let (hdr_len, val_len) = if is_explicit_4byte_vr(vr) {
            if pos + 12 > part10_bytes.len() {
                return Err(DimseError::Protocol("truncated Group 0002 header".to_string()));
            }
            let l = u32::from_le_bytes([
                part10_bytes[pos + 8],
                part10_bytes[pos + 9],
                part10_bytes[pos + 10],
                part10_bytes[pos + 11],
            ]) as usize;
            (12usize, l)
        } else {
            let l = u16::from_le_bytes([part10_bytes[pos + 6], part10_bytes[pos + 7]]) as usize;
            (8usize, l)
        };
        let val_start = pos + hdr_len;
        if val_start + val_len > part10_bytes.len() {
            return Err(DimseError::Protocol("truncated Group 0002 value".to_string()));
        }
        let val = &part10_bytes[val_start..val_start + val_len];
        match elem {
            0x0002 => sop_class = Some(decode_uid_trimmed(val)),
            0x0003 => sop_inst = Some(decode_uid_trimmed(val)),
            0x0010 => ts_uid = Some(decode_uid_trimmed(val)),
            _ => {}
        }
        pos = val_start + val_len;
    }

    if sop_class.is_none() || sop_inst.is_none() {
        if let Ok(obj) = from_reader(Cursor::new(part10_bytes)) {
            if sop_class.is_none() {
                sop_class = obj
                    .element_opt(tags::SOP_CLASS_UID)
                    .ok()
                    .flatten()
                    .and_then(|e| e.to_str().ok())
                    .map(|s| decode_uid_trimmed(s.as_bytes()));
            }
            if sop_inst.is_none() {
                sop_inst = obj
                    .element_opt(tags::SOP_INSTANCE_UID)
                    .ok()
                    .flatten()
                    .and_then(|e| e.to_str().ok())
                    .map(|s| decode_uid_trimmed(s.as_bytes()));
            }
        }
    }

    let sop_class = sop_class
        .ok_or_else(|| DimseError::Protocol("missing SOPClassUID in Part-10 object".to_string()))?;
    let sop_inst = sop_inst
        .ok_or_else(|| DimseError::Protocol("missing SOPInstanceUID in Part-10 object".to_string()))?;
    let ts_uid = ts_uid.unwrap_or_else(|| "1.2.840.10008.1.2.1".to_string());

    Ok((sop_class, sop_inst, ts_uid, part10_bytes[pos..].to_vec()))
}

struct PendingMessage {
    command_bytes: Vec<u8>,
    command_done: bool,
    dataset_bytes: Vec<u8>,
    dataset_done: bool,
}

async fn read_dimse_message(
    stream: &mut TcpStream,
    config: &DimseConfig,
) -> Result<Option<(u8, DimseCommand, Option<Vec<u8>>)>, DimseError> {
    let mut pending_by_pc: HashMap<u8, PendingMessage> = HashMap::new();
    let max_pdu_read = (config.max_pdu_length as usize).max(65_536) + 128;

    loop {
        let pdu = tokio::time::timeout(config.io_timeout, read_pdu(stream, max_pdu_read))
            .await
            .map_err(|_| DimseError::Timeout)??;

        match pdu.pdu_type {
            PDU_RELEASE_RQ => {
                write_pdu(stream, PDU_RELEASE_RP, &[0u8; 4]).await?;
                return Ok(None);
            }
            PDU_ABORT => {
                return Err(DimseError::Aborted);
            }
            PDU_P_DATA_TF => {
                let pdvs = decode_p_data_pdvs(&pdu.payload)?;
                for pdv in pdvs {
                    let entry = pending_by_pc.entry(pdv.pc_id).or_insert_with(|| PendingMessage {
                        command_bytes: Vec::new(),
                        command_done: false,
                        dataset_bytes: Vec::new(),
                        dataset_done: false,
                    });
                    if pdv.is_command {
                        entry.command_bytes.extend_from_slice(&pdv.data);
                        if pdv.is_last {
                            entry.command_done = true;
                        }
                    } else {
                        if entry.dataset_bytes.len() + pdv.data.len() > config.max_dataset_bytes {
                            return Err(DimseError::DatasetTooLarge(
                                entry.dataset_bytes.len() + pdv.data.len(),
                            ));
                        }
                        entry.dataset_bytes.extend_from_slice(&pdv.data);
                        if pdv.is_last {
                            entry.dataset_done = true;
                        }
                    }

                    if entry.command_done {
                        let cmd = parse_dimse_command(&entry.command_bytes)?;
                        if cmd.data_set_type == DIMSE_NO_DATASET {
                            pending_by_pc.remove(&pdv.pc_id);
                            return Ok(Some((pdv.pc_id, cmd, None)));
                        } else if entry.dataset_done {
                            let done = pending_by_pc.remove(&pdv.pc_id).expect("entry present");
                            return Ok(Some((pdv.pc_id, cmd, Some(done.dataset_bytes))));
                        }
                    }
                }
            }
            other => {
                return Err(DimseError::Protocol(format!(
                    "unexpected PDU type 0x{other:02X} on active association"
                )));
            }
        }
    }
}

async fn handle_association(
    mut stream: TcpStream,
    peer: SocketAddr,
    store: Arc<DicomLanceStore>,
    config: DimseConfig,
) -> Result<(), DimseError> {
    let max_pdu = config.max_pdu_length.clamp(4096, 1_048_576);
    let rq_pdu = tokio::time::timeout(
        config.io_timeout,
        read_pdu(&mut stream, (max_pdu as usize).max(65_536)),
    )
    .await
    .map_err(|_| DimseError::Timeout)??;

    if rq_pdu.pdu_type != PDU_ASSOCIATE_RQ {
        return Err(DimseError::Protocol(format!(
            "expected A-ASSOCIATE-RQ (0x01), got 0x{:02X}",
            rq_pdu.pdu_type
        )));
    }
    let rq = parse_associate_rq(&rq_pdu.payload)?;
    let local_ae = validate_ae_title(&config.ae_title)?;
    if config.strict_ae_title && rq.called_ae != local_ae {
        let rj = encode_associate_rj(1, 1, 7);
        write_pdu(&mut stream, PDU_ASSOCIATE_RJ, &rj).await?;
        return Err(DimseError::Rejected {
            result: 1,
            diag_source: 1,
            reason: 7,
        });
    }

    let accepted = negotiate_presentation_contexts(&rq.presentation_contexts);
    let mut pc_transfer_syntax: HashMap<u8, String> = HashMap::new();
    for item in &accepted {
        if item.result == 0 {
            if let Some(ref ts) = item.transfer_syntax {
                pc_transfer_syntax.insert(item.id, ts.clone());
            }
        }
    }

    let ac = AssociateAc {
        protocol_version: 1,
        called_ae: local_ae,
        calling_ae: rq.calling_ae.clone(),
        application_context: APPLICATION_CONTEXT_UID.to_string(),
        presentation_contexts: accepted,
        max_pdu_length: max_pdu,
        impl_class_uid: Some(IMPL_CLASS_UID.to_string()),
        impl_version_name: Some(IMPL_VERSION_NAME.to_string()),
    };
    let ac_payload = encode_associate_ac(&ac)?;
    write_pdu(&mut stream, PDU_ASSOCIATE_AC, &ac_payload).await?;
    let peer_max_pdu = rq.max_pdu_length;

    tracing::debug!(
        %peer,
        calling_ae = %rq.calling_ae,
        called_ae = %rq.called_ae,
        contexts = pc_transfer_syntax.len(),
        "DIMSE association accepted"
    );

    loop {
        let Some((pc_id, cmd, dataset_opt)) = read_dimse_message(&mut stream, &config).await? else {
            return Ok(());
        };

        match cmd.command_field {
            CMD_C_ECHO_RQ => {
                let rsp = DimseCommand {
                    affected_sop_class_uid: cmd.affected_sop_class_uid,
                    command_field: CMD_C_ECHO_RSP,
                    message_id: None,
                    message_id_being_responded_to: cmd.message_id,
                    priority: None,
                    data_set_type: DIMSE_NO_DATASET,
                    status: Some(DIMSE_STATUS_SUCCESS),
                    affected_sop_instance_uid: None,
                };
                let rsp_bytes = encode_dimse_command(&rsp);
                write_pdata_message(&mut stream, pc_id, true, &rsp_bytes, peer_max_pdu).await?;
            }
            CMD_C_STORE_RQ => {
                let sop_inst = cmd.affected_sop_instance_uid.clone().unwrap_or_default();
                let status = if let (Some(ts_uid), Some(ds_bytes)) =
                    (pc_transfer_syntax.get(&pc_id).cloned(), dataset_opt)
                {
                    let sop_class = cmd.affected_sop_class_uid.clone();
                    let part10 = build_part10_from_dimse_dataset(
                        &sop_class,
                        &sop_inst,
                        &ts_uid,
                        &ds_bytes,
                    );
                    let deid_opt = config.deid.enabled.then(|| config.deid.clone());
                    let parse_res = tokio::task::spawn_blocking(move || {
                        parse_dicom_instances_with_deid(&[Bytes::from(part10)], deid_opt.as_ref())
                    })
                    .await;

                    match parse_res {
                        Ok(Ok(series)) if !series.is_empty() => match store.ingest(&series).await {
                            Ok(report) => {
                                tracing::info!(
                                    %peer,
                                    calling_ae = %rq.calling_ae,
                                    sop_instance_uid = %sop_inst,
                                    frames = report.frames_ingested,
                                    "DIMSE C-STORE ingested into Lance"
                                );
                                DIMSE_STATUS_SUCCESS
                            }
                            Err(err) => {
                                tracing::warn!(%peer, %err, "DIMSE C-STORE ingest failed");
                                DIMSE_STATUS_PROCESSING_FAILURE
                            }
                        },
                        Ok(Ok(_)) => DIMSE_STATUS_PROCESSING_FAILURE,
                        Ok(Err(err)) => {
                            tracing::warn!(%peer, %err, "DIMSE C-STORE parse/decode failed");
                            DIMSE_STATUS_PROCESSING_FAILURE
                        }
                        Err(err) => {
                            tracing::warn!(%peer, %err, "DIMSE C-STORE blocking worker panicked");
                            DIMSE_STATUS_PROCESSING_FAILURE
                        }
                    }
                } else {
                    DIMSE_STATUS_REFUSED_UNSUPPORTED
                };

                let rsp = DimseCommand {
                    affected_sop_class_uid: cmd.affected_sop_class_uid,
                    command_field: CMD_C_STORE_RSP,
                    message_id: None,
                    message_id_being_responded_to: cmd.message_id,
                    priority: None,
                    data_set_type: DIMSE_NO_DATASET,
                    status: Some(status),
                    affected_sop_instance_uid: (!sop_inst.is_empty()).then_some(sop_inst),
                };
                let rsp_bytes = encode_dimse_command(&rsp);
                write_pdata_message(&mut stream, pc_id, true, &rsp_bytes, peer_max_pdu).await?;
            }
            other => {
                tracing::warn!(%peer, command_field = other, "unsupported DIMSE command");
                let _ = write_pdu(&mut stream, PDU_ABORT, &[0x00, 0x00, 0x02, 0x00]).await;
                return Err(DimseError::Protocol(format!(
                    "unsupported DIMSE command 0x{other:04X}"
                )));
            }
        }
    }
}

/// Starts an asynchronous DICOM DIMSE-C (`C-ECHO` / `C-STORE`) SCP listener writing directly to `DicomLanceStore`.
pub async fn serve_dimse_scp(
    listener: TcpListener,
    store: Arc<DicomLanceStore>,
    config: DimseConfig,
) -> Result<(), DimseError> {
    let _ = validate_ae_title(&config.ae_title)?;
    let semaphore = Arc::new(Semaphore::new(config.max_concurrent_associations.max(1)));
    let config_arc = Arc::new(config);

    loop {
        let (stream, peer) = listener.accept().await?;
        let permit = Arc::clone(&semaphore).acquire_owned().await;
        let Ok(permit) = permit else {
            return Ok(());
        };
        let store_cloned = Arc::clone(&store);
        let cfg_cloned = (*config_arc).clone();

        tokio::spawn(async move {
            let _permit = permit;
            if let Err(err) = handle_association(stream, peer, store_cloned, cfg_cloned).await {
                tracing::debug!(%peer, %err, "DIMSE association ended");
            }
        });
    }
}

/// Opens a DIMSE association, issues a `C-ECHO-RQ`, releases cleanly, and returns the DIMSE status code.
pub async fn send_c_echo(
    addr: SocketAddr,
    calling_ae: &str,
    called_ae: &str,
) -> Result<u16, DimseError> {
    let calling = validate_ae_title(calling_ae)?;
    let called = validate_ae_title(called_ae)?;
    let mut stream = TcpStream::connect(addr).await?;

    let rq = AssociateRq {
        protocol_version: 1,
        called_ae: called,
        calling_ae: calling,
        application_context: APPLICATION_CONTEXT_UID.to_string(),
        presentation_contexts: vec![ProposedContext {
            id: 1,
            abstract_syntax: VERIFICATION_SOP_CLASS_UID.to_string(),
            transfer_syntaxes: vec![
                "1.2.840.10008.1.2.1".to_string(),
                "1.2.840.10008.1.2".to_string(),
            ],
        }],
        max_pdu_length: 65_536,
        impl_class_uid: Some(IMPL_CLASS_UID.to_string()),
        impl_version_name: Some(IMPL_VERSION_NAME.to_string()),
    };
    write_pdu(&mut stream, PDU_ASSOCIATE_RQ, &encode_associate_rq(&rq)?).await?;

    let ac_pdu = read_pdu(&mut stream, 65_536).await?;
    match ac_pdu.pdu_type {
        PDU_ASSOCIATE_RJ if ac_pdu.payload.len() >= 4 => {
            return Err(DimseError::Rejected {
                result: ac_pdu.payload[1],
                diag_source: ac_pdu.payload[2],
                reason: ac_pdu.payload[3],
            });
        }
        PDU_ASSOCIATE_AC => {}
        other => {
            return Err(DimseError::Protocol(format!(
                "expected A-ASSOCIATE-AC, got 0x{other:02X}"
            )));
        }
    }
    let ac = parse_associate_ac(&ac_pdu.payload)?;
    let accepted = ac
        .presentation_contexts
        .iter()
        .find(|pc| pc.id == 1 && pc.result == 0)
        .ok_or_else(|| DimseError::Protocol("Verification SOP Class rejected".to_string()))?;

    let cmd = DimseCommand {
        affected_sop_class_uid: VERIFICATION_SOP_CLASS_UID.to_string(),
        command_field: CMD_C_ECHO_RQ,
        message_id: Some(1),
        message_id_being_responded_to: None,
        priority: None,
        data_set_type: DIMSE_NO_DATASET,
        status: None,
        affected_sop_instance_uid: None,
    };
    write_pdata_message(
        &mut stream,
        accepted.id,
        true,
        &encode_dimse_command(&cmd),
        ac.max_pdu_length,
    )
    .await?;

    let status = loop {
        let pdu = read_pdu(&mut stream, 65_536).await?;
        if pdu.pdu_type == PDU_P_DATA_TF {
            let pdvs = decode_p_data_pdvs(&pdu.payload)?;
            if let Some(pdv) = pdvs.into_iter().find(|p| p.is_command) {
                let rsp = parse_dimse_command(&pdv.data)?;
                break rsp.status.unwrap_or(DIMSE_STATUS_PROCESSING_FAILURE);
            }
        }
    };

    write_pdu(&mut stream, PDU_RELEASE_RQ, &[0u8; 4]).await?;
    let _ = read_pdu(&mut stream, 1024).await?;
    Ok(status)
}

/// Pushes a batch of DICOM Part-10 objects over DIMSE `C-STORE` and returns each instance's DIMSE status code.
pub async fn send_c_store_part10_batch(
    addr: SocketAddr,
    calling_ae: &str,
    called_ae: &str,
    part10_files: &[&[u8]],
) -> Result<Vec<u16>, DimseError> {
    if part10_files.is_empty() {
        return Ok(Vec::new());
    }
    let calling = validate_ae_title(calling_ae)?;
    let called = validate_ae_title(called_ae)?;

    let mut extracted = Vec::with_capacity(part10_files.len());
    let mut pc_key_to_id: HashMap<(String, String), u8> = HashMap::new();
    let mut proposed = Vec::new();
    let mut next_pc_id = 1u8;

    for raw in part10_files {
        let (sop_class, sop_inst, ts_uid, ds_bytes) = extract_dimse_dataset_from_part10(raw)?;
        let key = (sop_class.clone(), ts_uid.clone());
        let pc_id = if let Some(&id) = pc_key_to_id.get(&key) {
            id
        } else {
            let id = next_pc_id;
            next_pc_id = next_pc_id
                .checked_add(2)
                .ok_or_else(|| DimseError::Protocol("exceeded max presentation contexts per association".to_string()))?;
            pc_key_to_id.insert(key, id);
            proposed.push(ProposedContext {
                id,
                abstract_syntax: sop_class.clone(),
                transfer_syntaxes: vec![ts_uid.clone()],
            });
            id
        };
        extracted.push((pc_id, sop_class, sop_inst, ds_bytes));
    }

    let mut stream = TcpStream::connect(addr).await?;
    let rq = AssociateRq {
        protocol_version: 1,
        called_ae: called,
        calling_ae: calling,
        application_context: APPLICATION_CONTEXT_UID.to_string(),
        presentation_contexts: proposed,
        max_pdu_length: 65_536,
        impl_class_uid: Some(IMPL_CLASS_UID.to_string()),
        impl_version_name: Some(IMPL_VERSION_NAME.to_string()),
    };
    write_pdu(&mut stream, PDU_ASSOCIATE_RQ, &encode_associate_rq(&rq)?).await?;

    let ac_pdu = read_pdu(&mut stream, 65_536).await?;
    match ac_pdu.pdu_type {
        PDU_ASSOCIATE_RJ if ac_pdu.payload.len() >= 4 => {
            return Err(DimseError::Rejected {
                result: ac_pdu.payload[1],
                diag_source: ac_pdu.payload[2],
                reason: ac_pdu.payload[3],
            });
        }
        PDU_ASSOCIATE_AC => {}
        other => {
            return Err(DimseError::Protocol(format!(
                "expected A-ASSOCIATE-AC, got 0x{other:02X}"
            )));
        }
    }
    let ac = parse_associate_ac(&ac_pdu.payload)?;
    let accepted_ids: HashMap<u8, u8> = ac
        .presentation_contexts
        .iter()
        .map(|pc| (pc.id, pc.result))
        .collect();

    let mut statuses = Vec::with_capacity(extracted.len());
    for (idx, (pc_id, sop_class, sop_inst, ds_bytes)) in extracted.into_iter().enumerate() {
        if accepted_ids.get(&pc_id).copied() != Some(0) {
            return Err(DimseError::Protocol(format!(
                "presentation context {pc_id} ({sop_class}) rejected"
            )));
        }
        let msg_id = (idx + 1) as u16;
        let cmd = DimseCommand {
            affected_sop_class_uid: sop_class,
            command_field: CMD_C_STORE_RQ,
            message_id: Some(msg_id),
            message_id_being_responded_to: None,
            priority: Some(0),
            data_set_type: DIMSE_DATASET_PRESENT,
            status: None,
            affected_sop_instance_uid: Some(sop_inst),
        };
        write_pdata_message(
            &mut stream,
            pc_id,
            true,
            &encode_dimse_command(&cmd),
            ac.max_pdu_length,
        )
        .await?;
        write_pdata_message(&mut stream, pc_id, false, &ds_bytes, ac.max_pdu_length).await?;

        let mut cmd_buf = Vec::new();
        let mut got_last = false;
        let status = loop {
            let pdu = read_pdu(&mut stream, 65_536).await?;
            if pdu.pdu_type == PDU_ABORT {
                return Err(DimseError::Aborted);
            }
            if pdu.pdu_type == PDU_P_DATA_TF {
                for pdv in decode_p_data_pdvs(&pdu.payload)? {
                    if pdv.is_command {
                        cmd_buf.extend_from_slice(&pdv.data);
                        if pdv.is_last {
                            got_last = true;
                        }
                    }
                }
                if got_last {
                    let rsp = parse_dimse_command(&cmd_buf)?;
                    break rsp.status.unwrap_or(DIMSE_STATUS_PROCESSING_FAILURE);
                }
            }
        };
        statuses.push(status);
    }

    write_pdu(&mut stream, PDU_RELEASE_RQ, &[0u8; 4]).await?;
    let _ = read_pdu(&mut stream, 1024).await?;
    Ok(statuses)
}

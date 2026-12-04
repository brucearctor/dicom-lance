use std::cmp::Ordering;

use serde::Deserialize;

use crate::codecs::split_quoted_aware;
use crate::part10::{Part10TransferSyntax, SUPPORTED_WADO_INSTANCE_TRANSFER_SYNTAXES};
use crate::render::{
    parse_quality_param, RenderOptions, RenderedImageFormat, ViewportSpec, VoiLutFunction,
    WindowSpec, MAX_VIEWPORT_DIMENSION,
};
use crate::store::validate_sql_literal;

pub const SUPPORTED_WADO_URI_MEDIA_TYPES: &[&str] =
    &["application/dicom", "image/jpeg", "image/png"];

#[allow(non_snake_case)]
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WadoUriQuery {
    pub requestType: Option<String>,
    pub studyUID: Option<String>,
    pub seriesUID: Option<String>,
    pub objectUID: Option<String>,
    pub contentType: Option<String>,
    pub transferSyntax: Option<String>,
    pub anonymize: Option<String>,
    pub frameNumber: Option<String>,
    pub windowCenter: Option<String>,
    pub windowWidth: Option<String>,
    pub rows: Option<String>,
    pub columns: Option<String>,
    pub imageQuality: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WadoUriError {
    BadRequest(String),
    NotAcceptable(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum WadoUriTarget {
    Dicom {
        transfer_syntax: Part10TransferSyntax,
        anonymize: bool,
    },
    Rendered {
        format: RenderedImageFormat,
        frame_number: i32,
        options: RenderOptions,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedWadoUriRequest {
    pub study_uid: String,
    pub series_uid: String,
    pub object_uid: String,
    pub target: WadoUriTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestedMedia {
    Dicom,
    Image(RenderedImageFormat),
}

fn non_empty_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn require_uid(raw: Option<&str>, name: &str) -> Result<String, WadoUriError> {
    let val = non_empty_opt(raw).ok_or_else(|| {
        WadoUriError::BadRequest(format!("missing required WADO-URI parameter '{name}'"))
    })?;
    validate_sql_literal(val, name).map_err(|e| WadoUriError::BadRequest(e.to_string()))?;
    Ok(val.to_string())
}

fn parse_anonymize(raw: Option<&str>) -> Result<bool, WadoUriError> {
    match non_empty_opt(raw) {
        None => Ok(false),
        Some(v) => match v.to_ascii_lowercase().as_str() {
            "yes" | "true" | "1" => Ok(true),
            "no" | "false" | "0" => Ok(false),
            _ => Err(WadoUriError::BadRequest(format!(
                "invalid anonymize parameter {v:?}; expected yes or no"
            ))),
        },
    }
}

fn parse_content_type_list(raw: &str) -> Result<RequestedMedia, WadoUriError> {
    for item in split_quoted_aware(raw, ',') {
        let base = item
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if base.is_empty() {
            continue;
        }
        match base.as_str() {
            "application/dicom" => return Ok(RequestedMedia::Dicom),
            "image/jpeg" | "image/jpg" => {
                return Ok(RequestedMedia::Image(RenderedImageFormat::Jpeg))
            }
            "image/png" => return Ok(RequestedMedia::Image(RenderedImageFormat::Png)),
            "image/*" | "*/*" => return Ok(RequestedMedia::Image(RenderedImageFormat::Jpeg)),
            _ => continue,
        }
    }
    Err(WadoUriError::NotAcceptable(format!(
        "unsupported WADO contentType {raw:?}; supported media types: {}",
        SUPPORTED_WADO_URI_MEDIA_TYPES.join(", ")
    )))
}

#[derive(Debug, Clone, Copy)]
struct AcceptCandidate {
    q: f32,
    specificity: u8,
    order: usize,
    media: RequestedMedia,
}

fn negotiate_wado_uri_accept(accept_header: Option<&str>) -> Result<RequestedMedia, WadoUriError> {
    let raw = match non_empty_opt(accept_header) {
        Some(s) => s,
        // DICOM PS3.18 Table 6.2-1: default representation for single-frame image objects is image/jpeg.
        None => return Ok(RequestedMedia::Image(RenderedImageFormat::Jpeg)),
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
        let base_type = base_raw.trim().to_ascii_lowercase();
        let mut q = 1.0_f32;
        let mut q_valid = true;

        for seg in segments.iter().skip(1) {
            if let Some((k, v)) = seg.split_once('=') {
                if k.trim().eq_ignore_ascii_case("q") {
                    match v.trim().parse::<f32>() {
                        Ok(parsed) if parsed.is_finite() && (0.0..=1.0).contains(&parsed) => {
                            q = parsed;
                        }
                        _ => q_valid = false,
                    }
                }
            }
        }
        if !q_valid || q <= 0.0 {
            continue;
        }

        let matched = match base_type.as_str() {
            "application/dicom" => Some((3, RequestedMedia::Dicom)),
            "image/jpeg" | "image/jpg" => {
                Some((3, RequestedMedia::Image(RenderedImageFormat::Jpeg)))
            }
            "image/png" => Some((3, RequestedMedia::Image(RenderedImageFormat::Png))),
            "image/*" => Some((1, RequestedMedia::Image(RenderedImageFormat::Jpeg))),
            "*/*" => Some((0, RequestedMedia::Image(RenderedImageFormat::Jpeg))),
            _ => None,
        };
        if let Some((specificity, media)) = matched {
            candidates.push(AcceptCandidate {
                q,
                specificity,
                order,
                media,
            });
        }
    }

    candidates.sort_by(|a, b| {
        b.q.total_cmp(&a.q)
            .then_with(|| b.specificity.cmp(&a.specificity))
            .then_with(|| a.order.cmp(&b.order))
            .then_with(|| Ordering::Equal)
    });

    candidates
        .into_iter()
        .next()
        .map(|c| c.media)
        .ok_or_else(|| {
            WadoUriError::NotAcceptable(format!(
                "unsupported WADO Accept header {raw:?}; supported media types: {}",
                SUPPORTED_WADO_URI_MEDIA_TYPES.join(", ")
            ))
        })
}

fn parse_dim_bound(raw: &str, name: &str) -> Result<u32, WadoUriError> {
    let parsed = raw
        .parse::<u32>()
        .map_err(|_| WadoUriError::BadRequest(format!("invalid integer for '{name}': {raw:?}")))?;
    if parsed == 0 || parsed > MAX_VIEWPORT_DIMENSION {
        return Err(WadoUriError::BadRequest(format!(
            "'{name}' must be in 1..={MAX_VIEWPORT_DIMENSION}, got {parsed}"
        )));
    }
    Ok(parsed)
}

/// Parses and validates a legacy DICOM PS3.18 WADO-URI (`GET /wado`) request.
pub fn parse_wado_uri_request(
    query: &WadoUriQuery,
    accept_header: Option<&str>,
) -> Result<ParsedWadoUriRequest, WadoUriError> {
    let req_type = non_empty_opt(query.requestType.as_deref()).ok_or_else(|| {
        WadoUriError::BadRequest("missing required WADO-URI parameter 'requestType'".to_string())
    })?;
    if !req_type.eq_ignore_ascii_case("WADO") {
        return Err(WadoUriError::BadRequest(format!(
            "unsupported requestType {req_type:?}; expected 'WADO'"
        )));
    }

    let study_uid = require_uid(query.studyUID.as_deref(), "studyUID")?;
    let series_uid = require_uid(query.seriesUID.as_deref(), "seriesUID")?;
    let object_uid = require_uid(query.objectUID.as_deref(), "objectUID")?;
    let anonymize = parse_anonymize(query.anonymize.as_deref())?;

    let media = if let Some(ct) = non_empty_opt(query.contentType.as_deref()) {
        parse_content_type_list(ct)?
    } else {
        negotiate_wado_uri_accept(accept_header)?
    };

    let target = match media {
        RequestedMedia::Dicom => {
            let transfer_syntax = match non_empty_opt(query.transferSyntax.as_deref()) {
                None | Some("*") => Part10TransferSyntax::ExplicitVrLittleEndian,
                Some(ts) => Part10TransferSyntax::from_uid(ts).ok_or_else(|| {
                    WadoUriError::NotAcceptable(format!(
                        "unsupported WADO transferSyntax {ts:?}; supported transfer syntaxes: {}",
                        SUPPORTED_WADO_INSTANCE_TRANSFER_SYNTAXES.join(", ")
                    ))
                })?,
            };
            WadoUriTarget::Dicom {
                transfer_syntax,
                anonymize,
            }
        }
        RequestedMedia::Image(format) => {
            let frame_number = match non_empty_opt(query.frameNumber.as_deref()) {
                None => 1,
                Some(raw) => {
                    let parsed = raw.parse::<i32>().map_err(|_| {
                        WadoUriError::BadRequest(format!("invalid frameNumber {raw:?}"))
                    })?;
                    if parsed < 1 {
                        return Err(WadoUriError::BadRequest(format!(
                            "frameNumber must be >= 1, got {parsed}"
                        )));
                    }
                    parsed
                }
            };

            let window = match (
                non_empty_opt(query.windowCenter.as_deref()),
                non_empty_opt(query.windowWidth.as_deref()),
            ) {
                (None, None) => None,
                (Some(c_raw), Some(w_raw)) => {
                    let center = c_raw
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| {
                            WadoUriError::BadRequest(format!(
                                "invalid finite windowCenter {c_raw:?}"
                            ))
                        })?;
                    let width = w_raw
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| {
                            WadoUriError::BadRequest(format!(
                                "invalid finite windowWidth {w_raw:?}"
                            ))
                        })?;
                    if width <= 0.0 {
                        return Err(WadoUriError::BadRequest(format!(
                            "windowWidth must be > 0, got {width}"
                        )));
                    }
                    Some(WindowSpec {
                        center,
                        width,
                        function: VoiLutFunction::Linear,
                    })
                }
                _ => {
                    return Err(WadoUriError::BadRequest(
                        "windowCenter and windowWidth must be specified together".to_string(),
                    ));
                }
            };

            let rows = non_empty_opt(query.rows.as_deref())
                .map(|r| parse_dim_bound(r, "rows"))
                .transpose()?;
            let columns = non_empty_opt(query.columns.as_deref())
                .map(|c| parse_dim_bound(c, "columns"))
                .transpose()?;
            let viewport = match (columns, rows) {
                (Some(width), Some(height)) => Some(ViewportSpec { width, height }),
                (Some(width), None) => Some(ViewportSpec {
                    width,
                    height: MAX_VIEWPORT_DIMENSION,
                }),
                (None, Some(height)) => Some(ViewportSpec {
                    width: MAX_VIEWPORT_DIMENSION,
                    height,
                }),
                (None, None) => None,
            };

            let quality_opt = match non_empty_opt(query.imageQuality.as_deref()) {
                None => None,
                Some(raw) => Some(raw.parse::<u8>().map_err(|_| {
                    WadoUriError::BadRequest(format!("invalid imageQuality {raw:?}"))
                })?),
            };
            let quality = parse_quality_param(quality_opt).map_err(WadoUriError::BadRequest)?;

            WadoUriTarget::Rendered {
                format,
                frame_number,
                options: RenderOptions {
                    window,
                    viewport,
                    quality,
                },
            }
        }
    };

    Ok(ParsedWadoUriRequest {
        study_uid,
        series_uid,
        object_uid,
        target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_query() -> WadoUriQuery {
        WadoUriQuery {
            requestType: Some("WADO".to_string()),
            studyUID: Some("1.2.3".to_string()),
            seriesUID: Some("1.2.3.4".to_string()),
            objectUID: Some("1.2.3.4.5".to_string()),
            ..WadoUriQuery::default()
        }
    }

    #[test]
    fn wado_uri_defaults_and_required_params() {
        let mut missing_rt = base_query();
        missing_rt.requestType = None;
        assert!(matches!(
            parse_wado_uri_request(&missing_rt, None),
            Err(WadoUriError::BadRequest(_))
        ));

        let mut bad_rt = base_query();
        bad_rt.requestType = Some("QIDO".to_string());
        assert!(matches!(
            parse_wado_uri_request(&bad_rt, None),
            Err(WadoUriError::BadRequest(_))
        ));

        let mut bad_uid = base_query();
        bad_uid.objectUID = Some("1.2.3' OR 1=1".to_string());
        assert!(matches!(
            parse_wado_uri_request(&bad_uid, None),
            Err(WadoUriError::BadRequest(_))
        ));

        // No contentType and no Accept defaults to image/jpeg per PS3.18.
        let parsed = parse_wado_uri_request(&base_query(), None).expect("default WADO-URI");
        assert_eq!(
            parsed.target,
            WadoUriTarget::Rendered {
                format: RenderedImageFormat::Jpeg,
                frame_number: 1,
                options: RenderOptions {
                    window: None,
                    viewport: None,
                    quality: 85,
                },
            }
        );
    }

    #[test]
    fn wado_uri_content_type_precedence_and_accept_negotiation() {
        let mut q = base_query();
        q.contentType = Some("application/dicom".to_string());
        q.anonymize = Some("yes".to_string());
        q.transferSyntax = Some("1.2.840.10008.1.2".to_string());
        // contentType takes precedence over Accept header.
        let parsed = parse_wado_uri_request(&q, Some("image/png")).expect("dicom precedence");
        assert_eq!(
            parsed.target,
            WadoUriTarget::Dicom {
                transfer_syntax: Part10TransferSyntax::ImplicitVrLittleEndian,
                anonymize: true,
            }
        );

        let q_plain = base_query();
        let parsed_png =
            parse_wado_uri_request(&q_plain, Some("image/png;q=0.9, image/jpeg;q=0.5"))
                .expect("png from Accept");
        assert!(matches!(
            parsed_png.target,
            WadoUriTarget::Rendered {
                format: RenderedImageFormat::Png,
                ..
            }
        ));

        let mut q_bad_ct = base_query();
        q_bad_ct.contentType = Some("application/pdf".to_string());
        assert!(matches!(
            parse_wado_uri_request(&q_bad_ct, None),
            Err(WadoUriError::NotAcceptable(_))
        ));

        let mut q_bad_ts = base_query();
        q_bad_ts.contentType = Some("application/dicom".to_string());
        q_bad_ts.transferSyntax = Some("1.2.840.10008.1.2.4.999".to_string());
        assert!(matches!(
            parse_wado_uri_request(&q_bad_ts, None),
            Err(WadoUriError::NotAcceptable(_))
        ));
    }

    #[test]
    fn wado_uri_rendered_parameters_validation() {
        let mut q = base_query();
        q.contentType = Some("image/png".to_string());
        q.frameNumber = Some("3".to_string());
        q.windowCenter = Some("-600".to_string());
        q.windowWidth = Some("1500".to_string());
        q.rows = Some("256".to_string());
        q.columns = Some("512".to_string());
        q.imageQuality = Some("92".to_string());

        let parsed = parse_wado_uri_request(&q, None).expect("valid rendered query");
        assert_eq!(
            parsed.target,
            WadoUriTarget::Rendered {
                format: RenderedImageFormat::Png,
                frame_number: 3,
                options: RenderOptions {
                    window: Some(WindowSpec {
                        center: -600.0,
                        width: 1500.0,
                        function: VoiLutFunction::Linear,
                    }),
                    viewport: Some(ViewportSpec {
                        width: 512,
                        height: 256,
                    }),
                    quality: 92,
                },
            }
        );

        let mut q_half_win = base_query();
        q_half_win.windowCenter = Some("40".to_string());
        assert!(matches!(
            parse_wado_uri_request(&q_half_win, None),
            Err(WadoUriError::BadRequest(_))
        ));

        let mut q_zero_frame = base_query();
        q_zero_frame.frameNumber = Some("0".to_string());
        assert!(matches!(
            parse_wado_uri_request(&q_zero_frame, None),
            Err(WadoUriError::BadRequest(_))
        ));

        let mut q_bad_quality = base_query();
        q_bad_quality.imageQuality = Some("101".to_string());
        assert!(matches!(
            parse_wado_uri_request(&q_bad_quality, None),
            Err(WadoUriError::BadRequest(_))
        ));

        let mut q_bad_anon = base_query();
        q_bad_anon.anonymize = Some("maybe".to_string());
        assert!(matches!(
            parse_wado_uri_request(&q_bad_anon, None),
            Err(WadoUriError::BadRequest(_))
        ));
    }
}

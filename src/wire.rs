// Copyright (c) 2026 Faraz Vahedi <kfv@FreeBSD.org>
//
// SPDX-License-Identifier: BSD-2-Clause

//! The wire format, without a transport: for callers that send requests
//! through an HTTP client of their own.
//!
//! Every JSON operation is an [`Operation`] constant here, typed by its
//! request and response.  [`Client`](crate::Client) sends through the same
//! constants, so the two can't drift apart.  To call one yourself:
//!
//! 1. `POST` [`Operation::body`] to `base URL + `[`Operation::path`], with
//!    `Content-Type: application/json`, `Accept: application/json` and
//!    `Authorization: `[`authorization`]`(token)`.
//! 2. Read at most [`MAX_RESPONSE_BYTES`] of the response.
//! 3. Hand the status and body to [`Operation::decode`], which applies the
//!    success rule described at the crate root.
//!
//! ```
//! use zohal::wire;
//! use zohal::identity::ShahkarRequest;
//!
//! let req = ShahkarRequest {
//!     mobile: "09120000000".into(),
//!     national_code: "0012345678".into(),
//! };
//! assert_eq!(wire::SHAHKAR.path(), "/api/v0/services/inquiry/shahkar");
//! let _body: Vec<u8> = wire::SHAHKAR.body(&req)?;
//! // ... send it, then:
//! let reply = br#"{"response_body":{"data":{"matched":true}},"result":1}"#;
//! assert!(wire::SHAHKAR.decode(200, reply)?.matched);
//! # Ok::<(), zohal::Error>(())
//! ```
//!
//! The other three operations follow the same pattern with their own
//! shapes: the one `GET`, [`liveness_result`], builds its path from the
//! session id; the two uploads, [`NATIONAL_CARD_OCR`] and
//! [`UPLOAD_MEDIA`], describe their forms as [`Field`]s for an encoder of
//! your own, or for [`encode_form`] when the files are small.

use std::fmt;
use std::marker::PhantomData;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{ApiError, Error, ResultCode};
use crate::{Matched, bank, biometric, general, identity};

/// Zohal's production endpoint.
pub const DEFAULT_BASE_URL: &str = "https://service.zohal.io";

/// Upper bound on a response body.  The largest documented payload is the
/// national card OCR result with a Base64 face photo, which is well under
/// this.
pub const MAX_RESPONSE_BYTES: usize = 8 << 20;

/// The `Authorization` header value for `token`.  Refuses a token that
/// can't be a header value, so it never splits a request.
///
/// The value carries the token: mark the header sensitive in your HTTP
/// client, and keep it out of logs and error messages.
pub fn authorization(token: &str) -> Result<String, Error> {
    if token.is_empty() {
        return Err(Error::InvalidArgument("token is empty"));
    }
    if !token
        .bytes()
        .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
    {
        return Err(Error::InvalidArgument(
            "token is not a valid header value",
        ));
    }
    Ok(format!("Bearer {token}"))
}

/// One JSON operation: `POST` a `Req` to its path, get a `Resp` back.
pub struct Operation<Req, Resp> {
    path: &'static str,
    shape: Shape,
    types: PhantomData<fn(&Req) -> Resp>,
}

impl<Req, Resp> Operation<Req, Resp> {
    const fn new(path: &'static str, shape: Shape) -> Self {
        Operation {
            path,
            shape,
            types: PhantomData,
        }
    }

    /// The path, to append to the base URL.
    pub const fn path(&self) -> &'static str {
        self.path
    }
}

impl<Req: Serialize, Resp: DeserializeOwned> Operation<Req, Resp> {
    /// The request body.
    pub fn body(&self, req: &Req) -> Result<Vec<u8>, Error> {
        serde_json::to_vec(req)
            .map_err(|_| Error::InvalidArgument("request does not serialise"))
    }

    /// The response, classified as the crate root describes: only a 2xx
    /// status with `result` 1 and no error code is a success.
    pub fn decode(&self, status: u16, body: &[u8]) -> Result<Resp, Error> {
        decode(status, body, self.shape)
    }
}

impl<Req, Resp> Clone for Operation<Req, Resp> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Req, Resp> Copy for Operation<Req, Resp> {}

impl<Req, Resp> fmt::Debug for Operation<Req, Resp> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Operation")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Where the payload sits in a successful response.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Shape {
    /// `{"response_body": {"data": T, "message", "error_code"}, "result"}`
    Data,
    /// `{"response_body": T, "result"}`, used by the biometric endpoints.
    Bare,
}

#[derive(serde::Deserialize)]
struct Envelope {
    // A crash path at Zohal emits the misspelt key.
    #[serde(alias = "reponse_body")]
    response_body: Option<Value>,
    result: Option<i64>,
}

/// Classifies a response.  Success requires all of a 2xx status, `result`
/// 1, and no `error_code` (or `error`, on the crash path); anything else is
/// an [`ApiError`].  Only then is the payload decoded.
pub(crate) fn decode<T: DeserializeOwned>(
    status: u16,
    body: &[u8],
    shape: Shape,
) -> Result<T, Error> {
    let ok_status = (200..300).contains(&status);
    let env: Envelope = match serde_json::from_slice(body) {
        Ok(env) => env,
        Err(source) if ok_status => {
            return Err(Error::Decode { status, source });
        }
        Err(_) => {
            return Err(Error::Api(ApiError {
                status,
                result: None,
                code: None,
                message: None,
            }));
        }
    };
    let mut rb = env.response_body.unwrap_or(Value::Null);
    let code = ["error_code", "error"]
        .iter()
        .find_map(|k| rb.get(k).filter(|v| !v.is_null()))
        .map(|v| match v {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        });
    if !ok_status || env.result != Some(1) || code.is_some() {
        return Err(Error::Api(ApiError {
            status,
            result: env.result.map(ResultCode::from_code),
            code,
            message: rb
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }));
    }
    let payload = match shape {
        Shape::Data => {
            rb.get_mut("data").map(Value::take).unwrap_or(Value::Null)
        }
        Shape::Bare => rb,
    };
    serde_json::from_value(payload)
        .map_err(|source| Error::Decode { status, source })
}

// identity
/// `POST /api/v0/services/inquiry/shahkar`.
pub const SHAHKAR: Operation<identity::ShahkarRequest, Matched> =
    Operation::new("/api/v0/services/inquiry/shahkar", Shape::Data);
/// `POST /api/v0/services/inquiry/company_inquiry`.
pub const COMPANY: Operation<identity::CompanyRequest, identity::Company> =
    Operation::new("/api/v0/services/inquiry/company_inquiry", Shape::Data);
/// `POST /api/v0/services/inquiry/company_inquiry/board_members`.
pub const COMPANY_BOARD_MEMBERS: Operation<
    identity::CompanyRequest,
    identity::BoardMembers,
> = Operation::new(
    "/api/v0/services/inquiry/company_inquiry/board_members",
    Shape::Data,
);
/// `POST /api/v0/services/inquiry/company_inquiry/board_members/history`.
pub const COMPANY_BOARD_MEMBERS_HISTORY: Operation<
    identity::CompanyRequest,
    identity::BoardMembersHistory,
> = Operation::new(
    "/api/v0/services/inquiry/company_inquiry/board_members/history",
    Shape::Data,
);
/// `POST /api/v0/services/inquiry/check_card_with_national_code`.
pub const MATCH_CARD_AND_NATIONAL_CODE: Operation<
    identity::CardNationalCodeRequest,
    Matched,
> = Operation::new(
    "/api/v0/services/inquiry/check_card_with_national_code",
    Shape::Data,
);
/// `POST /api/v0/services/inquiry/check_iban_with_national_code`.
pub const MATCH_IBAN_AND_NATIONAL_CODE: Operation<
    identity::IbanNationalCodeRequest,
    Matched,
> = Operation::new(
    "/api/v0/services/inquiry/check_iban_with_national_code",
    Shape::Data,
);
/// `POST /api/v0/services/inquiry/national_identity_inquiry`.
pub const NATIONAL_IDENTITY: Operation<
    identity::NationalIdentityRequest,
    identity::NationalIdentity,
> = Operation::new(
    "/api/v0/services/inquiry/national_identity_inquiry",
    Shape::Data,
);

// bank
/// `POST /api/v0/services/inquiry/card_to_iban`.
pub const CARD_TO_IBAN: Operation<bank::CardRequest, bank::CardIban> =
    Operation::new("/api/v0/services/inquiry/card_to_iban", Shape::Data);
/// `POST /api/v0/services/inquiry/iban`.
pub const IBAN: Operation<bank::IbanRequest, bank::IbanInfo> =
    Operation::new("/api/v0/services/inquiry/iban", Shape::Data);
/// `POST /api/v0/services/inquiry/card_inquiry`.
pub const CARD_HOLDER: Operation<bank::CardRequest, bank::CardHolder> =
    Operation::new("/api/v0/services/inquiry/card_inquiry", Shape::Data);
/// `POST /api/v0/services/inquiry/account_to_iban`.
pub const ACCOUNT_TO_IBAN: Operation<bank::AccountRequest, bank::AccountIban> =
    Operation::new("/api/v0/services/inquiry/account_to_iban", Shape::Data);
/// `POST /api/v0/services/inquiry/check_card_with_name`.
pub const MATCH_CARD_AND_NAME: Operation<bank::CardNameRequest, Matched> =
    Operation::new(
        "/api/v0/services/inquiry/check_card_with_name",
        Shape::Data,
    );
/// `POST /api/v0/services/inquiry/check_iban_with_name`.
pub const MATCH_IBAN_AND_NAME: Operation<bank::IbanNameRequest, Matched> =
    Operation::new(
        "/api/v0/services/inquiry/check_iban_with_name",
        Shape::Data,
    );
/// `POST /api/v0/services/inquiry/card_to_account`.
pub const CARD_TO_ACCOUNT: Operation<bank::CardRequest, bank::CardAccount> =
    Operation::new("/api/v0/services/inquiry/card_to_account", Shape::Data);
/// `POST /api/v0/services/inquiry/bounced_cheque`.
pub const BOUNCED_CHEQUES: Operation<
    bank::BouncedChequesRequest,
    bank::BouncedCheques,
> = Operation::new("/api/v0/services/inquiry/bounced_cheque", Shape::Data);
/// `POST /api/v0/services/inquiry/check_sayad_inquiry`.
pub const SAYAD_CHEQUE: Operation<bank::SayadRequest, bank::SayadCheque> =
    Operation::new("/api/v0/services/inquiry/check_sayad_inquiry", Shape::Data);
/// `POST /api/v0/services/inquiry/check_sayad_inquiry/chain`.
pub const SAYAD_TRANSFER_CHAIN: Operation<
    bank::SayadChainRequest,
    bank::SayadChain,
> = Operation::new(
    "/api/v0/services/inquiry/check_sayad_inquiry/chain",
    Shape::Data,
);
/// `POST /api/v0/services/inquiry/check_sayad_inquiry/submitted`.
pub const CHEQUE_SUBMITTED: Operation<
    bank::ChequeSubmittedRequest,
    bank::ChequeSubmitted,
> = Operation::new(
    "/api/v0/services/inquiry/check_sayad_inquiry/submitted",
    Shape::Data,
);

// general
/// `POST /api/v0/services/inquiry/postal_code_inquiry`.
pub const POSTAL_CODE: Operation<
    general::PostalCodeRequest,
    general::PostalCode,
> = Operation::new("/api/v0/services/inquiry/postal_code_inquiry", Shape::Data);
/// `POST /api/v0/services/inquiry/vehicle_inquiry/total_violations`.
pub const VEHICLE_VIOLATIONS_TOTAL: Operation<
    general::VehicleRequest,
    general::VehicleViolationsTotal,
> = Operation::new(
    "/api/v0/services/inquiry/vehicle_inquiry/total_violations",
    Shape::Data,
);
/// `POST /api/v0/services/inquiry/vehicle_inquiry/violations_details`.
pub const VEHICLE_VIOLATIONS_DETAILS: Operation<
    general::VehicleRequest,
    general::VehicleViolationsDetails,
> = Operation::new(
    "/api/v0/services/inquiry/vehicle_inquiry/violations_details",
    Shape::Data,
);
/// `POST /api/v0/services/inquiry/enamad_inquiry`.
pub const ENAMAD: Operation<general::EnamadRequest, general::Enamad> =
    Operation::new("/api/v0/services/inquiry/enamad_inquiry", Shape::Data);
/// `POST /api/v0/services/inquiry/persian_to_finglish`.
pub const PERSIAN_TO_ENGLISH: Operation<
    general::PersianToEnglishRequest,
    general::Finglish,
> = Operation::new("/api/v0/services/inquiry/persian_to_finglish", Shape::Data);
/// `POST /api/v0/services/inquiry/bill/electricity`.
pub const ELECTRICITY_BILL: Operation<
    general::BillRequest,
    general::ElectricityBill,
> = Operation::new("/api/v0/services/inquiry/bill/electricity", Shape::Data);
/// `POST /api/v0/services/inquiry/bill/fixed_line`.
pub const FIXED_LINE_BILL: Operation<
    general::FixedLineRequest,
    general::PhoneBill,
> = Operation::new("/api/v0/services/inquiry/bill/fixed_line", Shape::Data);
/// `POST /api/v0/services/inquiry/bill/gas`.
pub const GAS_BILL: Operation<general::BillRequest, general::GasBill> =
    Operation::new("/api/v0/services/inquiry/bill/gas", Shape::Data);
/// `POST /api/v0/services/inquiry/bill/irancell`.
pub const IRANCELL_BILL: Operation<general::MobileRequest, general::PhoneBill> =
    Operation::new("/api/v0/services/inquiry/bill/irancell", Shape::Data);
/// `POST /api/v0/services/inquiry/bill/mci`.
pub const MCI_BILL: Operation<general::MobileRequest, general::PhoneBill> =
    Operation::new("/api/v0/services/inquiry/bill/mci", Shape::Data);
/// `POST /api/v0/services/inquiry/bill/rightel`.
pub const RIGHTEL_BILL: Operation<general::MobileRequest, general::PhoneBill> =
    Operation::new("/api/v0/services/inquiry/bill/rightel", Shape::Data);
/// `POST /api/v0/services/inquiry/bill/water`.
pub const WATER_BILL: Operation<general::BillRequest, general::WaterBill> =
    Operation::new("/api/v0/services/inquiry/bill/water", Shape::Data);
/// `POST /api/v0/services/inquiry/voice_otp`.
pub const VOICE_OTP: Operation<general::VoiceOtpRequest, general::VoiceOtp> =
    Operation::new("/api/v0/services/inquiry/voice_otp", Shape::Data);

// biometric
/// `POST /api/v0/services/biometric/session/liveness/`.
pub const START_LIVENESS: Operation<
    biometric::LivenessRequest,
    biometric::LivenessSession,
> = Operation::new("/api/v0/services/biometric/session/liveness/", Shape::Bare);

// ---- The one GET operation. ----

/// A `GET` with a path built from its arguments, such as
/// [`liveness_result`].
pub struct Get<Resp> {
    path: String,
    shape: Shape,
    types: PhantomData<fn() -> Resp>,
}

impl<Resp: DeserializeOwned> Get<Resp> {
    /// The path, percent-encoded, to append to the base URL.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The response, under the same success rule as [`Operation`].
    pub fn decode(&self, status: u16, body: &[u8]) -> Result<Resp, Error> {
        decode(status, body, self.shape)
    }
}

impl<Resp> Clone for Get<Resp> {
    fn clone(&self) -> Self {
        Get {
            path: self.path.clone(),
            shape: self.shape,
            types: PhantomData,
        }
    }
}

impl<Resp> fmt::Debug for Get<Resp> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Get")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Appends `segment` to `out`, percent-encoding the same set as the `url`
/// crate does for a path segment of an http(s) URL, so this and
/// [`Client`](crate::Client) send identical paths.
fn push_segment(out: &mut String, segment: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in segment.as_bytes() {
        // Controls, non-ASCII, and the url crate's path-segment set.
        let encode = !(0x20..=0x7e).contains(&b)
            || matches!(
                b,
                b' ' | b'"'
                    | b'#'
                    | b'<'
                    | b'>'
                    | b'?'
                    | b'`'
                    | b'{'
                    | b'}'
                    | b'/'
                    | b'%'
                    // A path separator in http(s) URLs.
                    | b'\\'
            );
        if encode {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 15)]));
        } else {
            out.push(char::from(b));
        }
    }
}

/// `GET /api/v0/services/biometric/session/{session_id}/result/`
/// (`get_result`): the state of a liveness session.  Refuses an empty,
/// `.` or `..` id, which percent-encoding would not neutralise.
pub fn liveness_result(
    session_id: &str,
) -> Result<Get<biometric::LivenessResult>, Error> {
    if matches!(session_id, "" | "." | "..") {
        return Err(Error::InvalidArgument("session ID is not a path segment"));
    }
    let mut path = String::from("/api/v0/services/biometric/session/");
    push_segment(&mut path, session_id);
    path.push_str("/result/");
    Ok(Get {
        path,
        shape: Shape::Bare,
        types: PhantomData,
    })
}

// ---- The multipart uploads. ----

/// A `multipart/form-data` operation: `POST` a form to its path.  The
/// form's fields come from the function for the operation
/// ([`national_card_ocr`], [`upload_media`]).
pub struct Multipart<Resp> {
    path: &'static str,
    shape: Shape,
    types: PhantomData<fn() -> Resp>,
}

impl<Resp> Multipart<Resp> {
    const fn new(path: &'static str, shape: Shape) -> Self {
        Multipart {
            path,
            shape,
            types: PhantomData,
        }
    }

    /// The path, to append to the base URL.
    pub const fn path(&self) -> &'static str {
        self.path
    }
}

impl<Resp: DeserializeOwned> Multipart<Resp> {
    /// The response, under the same success rule as [`Operation`].
    pub fn decode(&self, status: u16, body: &[u8]) -> Result<Resp, Error> {
        decode(status, body, self.shape)
    }
}

impl<Resp> Clone for Multipart<Resp> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Resp> Copy for Multipart<Resp> {}

impl<Resp> fmt::Debug for Multipart<Resp> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Multipart")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// `POST /api/v0/services/inquiry/national_card_ocr` (`ocr-for-id-card`),
/// with the fields from [`national_card_ocr`].
pub const NATIONAL_CARD_OCR: Multipart<identity::NationalCardOcr> =
    Multipart::new("/api/v0/services/inquiry/national_card_ocr", Shape::Data);

/// `POST /api/v0/services/biometric/media/` (`upload_media`), with the
/// fields from [`upload_media`].
pub const UPLOAD_MEDIA: Multipart<biometric::Media> =
    Multipart::new("/api/v0/services/biometric/media/", Shape::Bare);

/// One field of a form, in the order it is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Field {
    /// A text field and its value.
    Text {
        /// The field's name.
        name: &'static str,
        /// Its value.
        value: String,
    },
    /// A file field.  Its bytes, file name and content type are the
    /// caller's: streamed by its own encoder, or given to [`encode_form`].
    File {
        /// The field's name.
        name: &'static str,
    },
}

/// One side of a national card, for [`national_card_ocr`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardSide {
    /// An image the caller uploads in the field.
    File,
    /// An image Zohal fetches itself.
    Url(String),
}

/// The fields of [`NATIONAL_CARD_OCR`]: either or both sides of the card.
pub fn national_card_ocr(
    front: Option<CardSide>,
    back: Option<CardSide>,
) -> Vec<Field> {
    [("national_card_front", front), ("national_card_back", back)]
        .into_iter()
        .filter_map(|(name, side)| {
            side.map(|side| match side {
                CardSide::File => Field::File { name },
                CardSide::Url(value) => Field::Text { name, value },
            })
        })
        .collect()
}

/// The fields of [`UPLOAD_MEDIA`]: the media's type, then the file.
pub fn upload_media(kind: biometric::MediaType) -> Vec<Field> {
    vec![
        Field::Text {
            name: "type",
            value: kind.as_str().to_owned(),
        },
        Field::File { name: "file" },
    ]
}

/// A file's bytes for [`encode_form`].
#[derive(Debug, Clone, Copy)]
pub struct FileData<'a> {
    /// Sent as the part's `filename`.
    pub file_name: &'a str,
    /// Sent as the part's `Content-Type` when given.
    pub content_type: Option<&'a str>,
    /// The contents.
    pub bytes: &'a [u8],
}

/// Encodes `fields` as `multipart/form-data` (RFC 7578) in memory, taking
/// each file field's data from `file` by field name.  Returns the
/// `Content-Type` header value and the body.
///
/// For small files.  The whole body is built in memory; stream larger ones
/// (a selfie video) through an encoder of your own, from the same fields.
///
/// `boundary` is 1 to 70 letters, digits and `'()+_,-./:=?`, and must not
/// occur in any value: choose it at random.  A file name or content type
/// with a quote, a control character or a line break is refused rather
/// than escaped, since receivers disagree on escaping.
pub fn encode_form<'a>(
    fields: &[Field],
    boundary: &str,
    mut file: impl FnMut(&str) -> Option<FileData<'a>>,
) -> Result<(String, Vec<u8>), Error> {
    let ok_boundary = !boundary.is_empty()
        && boundary.len() <= 70
        && boundary
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"'()+_,-./:=?".contains(&b));
    if !ok_boundary {
        return Err(Error::InvalidArgument("not a multipart boundary"));
    }
    let header_safe = |s: &str| !s.chars().any(|c| c == '"' || c.is_control());
    let delimiter = format!("--{boundary}");
    let mut body = Vec::new();
    for f in fields {
        let (name, value, file_name, content_type) = match f {
            Field::Text { name, value } => {
                (*name, value.as_bytes(), None, None)
            }
            Field::File { name } => {
                let d = file(name).ok_or(Error::InvalidArgument(
                    "no data for a file field",
                ))?;
                (*name, d.bytes, Some(d.file_name), d.content_type)
            }
        };
        if value
            .windows(delimiter.len())
            .any(|w| w == delimiter.as_bytes())
        {
            return Err(Error::InvalidArgument(
                "the boundary occurs in a value",
            ));
        }
        body.extend_from_slice(delimiter.as_bytes());
        body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        body.extend_from_slice(name.as_bytes());
        body.push(b'"');
        if let Some(n) = file_name {
            if !header_safe(n) {
                return Err(Error::InvalidArgument(
                    "file name can't go in a header",
                ));
            }
            body.extend_from_slice(b"; filename=\"");
            body.extend_from_slice(n.as_bytes());
            body.push(b'"');
        }
        if let Some(t) = content_type {
            if !header_safe(t) || !t.contains('/') {
                return Err(Error::InvalidArgument("not a content type"));
            }
            body.extend_from_slice(b"\r\nContent-Type: ");
            body.extend_from_slice(t.as_bytes());
        }
        body.extend_from_slice(b"\r\n\r\n");
        body.extend_from_slice(value);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(delimiter.as_bytes());
    body.extend_from_slice(b"--\r\n");
    Ok((format!("multipart/form-data; boundary={boundary}"), body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(r: Result<Matched, Error>) -> ApiError {
        match r {
            Err(Error::Api(e)) => e,
            other => panic!("expected Api error, got {other:?}"),
        }
    }

    #[test]
    fn data_success() {
        let body = br#"{"response_body":{"data":{"matched":false},"message":"x","error_code":null},"result":1}"#;
        let m: Matched = decode(200, body, Shape::Data).unwrap();
        assert!(!m.matched);
    }

    #[test]
    fn error_code_wins_over_result_and_status() {
        // As documented for `card-inquiry`: HTTP 200, result 1, yet a
        // failure.
        let body = br#"{"response_body":{"data":null,"message":"m","error_code":"CARD_NOT_FOUND"},"result":1}"#;
        let e = api(decode(200, body, Shape::Data));
        assert_eq!(e.status, 200);
        assert_eq!(e.result, Some(ResultCode::Success));
        assert_eq!(e.code.as_deref(), Some("CARD_NOT_FOUND"));
        assert_eq!(e.message.as_deref(), Some("m"));
    }

    #[test]
    fn misspelt_crash_envelope() {
        let body = r#"{"reponse_body": {"data": null, "message": "نا موفق", "error": "Internal Server Error"}, "result": 5}"#;
        let e = api(decode(500, body.as_bytes(), Shape::Data));
        assert_eq!(e.result, Some(ResultCode::InternalError));
        assert_eq!(e.code.as_deref(), Some("Internal Server Error"));
        assert_eq!(e.message.as_deref(), Some("نا موفق"));
    }

    #[test]
    fn non_json() {
        let e = api(decode(502, b"<html>bad gateway</html>", Shape::Data));
        assert_eq!(
            (e.status, e.result, e.code, e.message),
            (502, None, None, None)
        );
        assert!(matches!(
            decode::<Matched>(200, b"<html>", Shape::Data),
            Err(Error::Decode { status: 200, .. })
        ));
    }

    #[test]
    fn empty_data_on_success_is_a_decode_error() {
        let body = br#"{"response_body":{"data":{},"message":"x","error_code":null},"result":1}"#;
        assert!(matches!(
            decode::<Matched>(200, body, Shape::Data),
            Err(Error::Decode { .. })
        ));
    }

    #[test]
    fn bare_shape() {
        let body = br#"{"response_body":{"matched":true},"result":1}"#;
        let m: Matched = decode(200, body, Shape::Bare).unwrap();
        assert!(m.matched);
    }

    fn classify(
        status: u16,
        result: Option<i64>,
        code: &Option<Value>,
        error: &Option<Value>,
        shape: Shape,
    ) {
        let mut rb = serde_json::json!({"matched": true, "message": "m"});
        if matches!(shape, Shape::Data) {
            rb = serde_json::json!({"data": rb, "message": "m"});
        }
        if let Some(c) = code {
            rb["error_code"] = c.clone();
        }
        if let Some(e) = error {
            rb["error"] = e.clone();
        }
        let mut env = serde_json::json!({"response_body": rb});
        if let Some(r) = result {
            env["result"] = r.into();
        }
        let body = serde_json::to_vec(&env).unwrap();
        let want = (200..300).contains(&status)
            && result == Some(1)
            && code.as_ref().is_none_or(Value::is_null)
            && error.as_ref().is_none_or(Value::is_null);
        let got = decode::<Matched>(status, &body, shape);
        assert_eq!(got.is_ok(), want, "{env} at HTTP {status}: {got:?}");
        if let Err(Error::Api(e)) = got {
            assert_eq!(e.status, status);
            assert_eq!(e.result.map(ResultCode::code), result);
        }
    }

    /// Every combination of the three failure signals: only the all-clear
    /// one may succeed.
    #[test]
    fn classification_is_exhaustive() {
        let statuses = [200, 201, 299, 300, 400, 401, 404, 429, 500, 502, 503];
        let results =
            [None, Some(1), Some(0), Some(4), Some(5), Some(6), Some(7)];
        let codes = [
            None,
            Some(Value::Null),
            Some(Value::from("X")),
            Some(Value::from(3)),
            Some(Value::from("")),
        ];
        let errors = [None, Some(Value::Null), Some(Value::from("E"))];
        for status in statuses {
            for result in results {
                for code in &codes {
                    for error in &errors {
                        classify(status, result, code, error, Shape::Data);
                        classify(status, result, code, error, Shape::Bare);
                    }
                }
            }
        }
    }

    #[test]
    fn liveness_result_paths() {
        let g = liveness_result("sess-1").unwrap();
        assert_eq!(
            g.path(),
            "/api/v0/services/biometric/session/sess-1/result/"
        );
        let g = liveness_result("a/b?c %d").unwrap();
        assert_eq!(
            g.path(),
            "/api/v0/services/biometric/session/a%2Fb%3Fc%20%25d/result/"
        );
        for bad in ["", ".", ".."] {
            assert!(liveness_result(bad).is_err(), "{bad:?}");
        }
        let g = liveness_result("s").unwrap();
        assert_eq!(g.clone().path(), g.path());
        let body = br#"{"response_body":{"result":"matched","reason":"ACCEPT","type":"Liveness","status":"completed","completed_at":null},"result":1}"#;
        let r = liveness_result("s").unwrap().decode(200, body).unwrap();
        assert_eq!(r.reason, biometric::LivenessReason::Accept);
        assert_eq!(r.status, biometric::SessionStatus::Completed);
    }

    #[test]
    fn form_fields() {
        assert_eq!(national_card_ocr(None, None), vec![]);
        assert_eq!(
            national_card_ocr(
                Some(CardSide::File),
                Some(CardSide::Url("https://x/b.jpg".into()))
            ),
            vec![
                Field::File {
                    name: "national_card_front"
                },
                Field::Text {
                    name: "national_card_back",
                    value: "https://x/b.jpg".into()
                },
            ]
        );
        assert_eq!(
            upload_media(biometric::MediaType::SelfieVideo),
            vec![
                Field::Text {
                    name: "type",
                    value: "selfie_video".into()
                },
                Field::File { name: "file" },
            ]
        );
        assert_eq!(UPLOAD_MEDIA.path(), "/api/v0/services/biometric/media/");
    }

    #[test]
    fn encoded_forms() {
        let fields = upload_media(biometric::MediaType::SelfieVideo);
        let data = FileData {
            file_name: "selfie.mp4",
            content_type: Some("video/mp4"),
            bytes: b"\x00\x01video",
        };
        let (ct, body) =
            encode_form(&fields, "b0und4ry", |n| (n == "file").then_some(data))
                .unwrap();
        assert_eq!(ct, "multipart/form-data; boundary=b0und4ry");
        assert_eq!(
            body,
            b"--b0und4ry\r\n\
              Content-Disposition: form-data; name=\"type\"\r\n\r\n\
              selfie_video\r\n\
              --b0und4ry\r\n\
              Content-Disposition: form-data; name=\"file\"; filename=\"selfie.mp4\"\r\n\
              Content-Type: video/mp4\r\n\r\n\
              \x00\x01video\r\n\
              --b0und4ry--\r\n"
                .to_vec()
        );
        let refused = |r: Result<(String, Vec<u8>), Error>| {
            matches!(r, Err(Error::InvalidArgument(_)))
        };
        // A boundary that occurs in the data, or isn't one.
        let inside = FileData {
            bytes: b"x--b0und4ry",
            ..data
        };
        assert!(refused(encode_form(&fields, "b0und4ry", |_| Some(inside))));
        for b in ["", "has space", "x\r\n", &"b".repeat(71)] {
            assert!(refused(encode_form(&fields, b, |_| Some(data))), "{b:?}");
        }
        // A file name or type that would break the header; missing data.
        for (name, ct) in [
            ("a\"b", None),
            ("a\r\nb", None),
            ("ok", Some("x\ny/z")),
            ("ok", Some("nonsense")),
        ] {
            let d = FileData {
                file_name: name,
                content_type: ct,
                ..data
            };
            assert!(
                refused(encode_form(&fields, "b", |_| Some(d))),
                "{name:?} {ct:?}"
            );
        }
        assert!(refused(encode_form(&fields, "b", |_| None)));
    }

    #[test]
    fn authorization_values() {
        assert_eq!(authorization("t0k").unwrap(), "Bearer t0k");
        for bad in ["", "a\nb", "a\rb", "\u{7f}"] {
            assert!(
                matches!(authorization(bad), Err(Error::InvalidArgument(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn operations_round_trip() {
        let req = identity::ShahkarRequest {
            mobile: "09120000000".into(),
            national_code: "0012345678".into(),
        };
        let body: Value =
            serde_json::from_slice(&SHAHKAR.body(&req).unwrap()).unwrap();
        assert_eq!(body["mobile"], "09120000000");
        let reply = br#"{"response_body":{"data":{"matched":false},"error_code":null},"result":1}"#;
        assert!(!SHAHKAR.decode(200, reply).unwrap().matched);
        assert!(format!("{SHAHKAR:?}").contains("shahkar"));
    }
}

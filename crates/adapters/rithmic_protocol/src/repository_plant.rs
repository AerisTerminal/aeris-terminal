//! Ephemeral Repository-plant requests and agreement-review decoding.
//!
//! Rithmic exposes unaccepted exchange/market-data agreements and subscriber
//! self-certification exclusively on `REPOSITORY_PLANT` (`infra_type = 5`).

use crate::{
    DecodedControlMessage, OutboundRequest, ProtocolError, RithmicProtocolBackend,
    RithmicSessionError,
    session::{AuthenticatedConnection, map_protocol_error},
};
use aeris_provider_spi::{MarketDataUsageCapacity, PendingAgreement};
use core::fmt;
use std::time::Instant;

/// Official Rithmic web fallback portal when an FCM or system restricts
/// Repository-plant acceptance operations.
pub const RITHMIC_WEB_AGREEMENTS_URL: &str = "https://rtraderpro.rithmic.com/rtraderpro-web/";

#[cfg(rithmic_kit)]
pub(crate) const LIST_UNACCEPTED_AGREEMENTS_REQUEST: i32 = 500;
#[cfg(rithmic_kit)]
const LIST_UNACCEPTED_AGREEMENTS_RESPONSE: i32 = 501;
#[cfg(rithmic_kit)]
pub(crate) const ACCEPT_AGREEMENT_REQUEST: i32 = 504;
#[cfg(rithmic_kit)]
const ACCEPT_AGREEMENT_RESPONSE: i32 = 505;
#[cfg(rithmic_kit)]
pub(crate) const SHOW_AGREEMENT_REQUEST: i32 = 506;
#[cfg(rithmic_kit)]
const SHOW_AGREEMENT_RESPONSE: i32 = 507;
#[cfg(rithmic_kit)]
pub(crate) const SET_MARKET_DATA_SELF_CERT_REQUEST: i32 = 508;
#[cfg(rithmic_kit)]
const SET_MARKET_DATA_SELF_CERT_RESPONSE: i32 = 509;

#[cfg(rithmic_kit)]
pub(crate) const OUTBOUND_TEMPLATES: &[i32] = &[
    LIST_UNACCEPTED_AGREEMENTS_REQUEST,
    ACCEPT_AGREEMENT_REQUEST,
    SHOW_AGREEMENT_REQUEST,
    SET_MARKET_DATA_SELF_CERT_REQUEST,
];

const MAXIMUM_PENDING_AGREEMENTS: usize = 32;
const MAXIMUM_AGREEMENT_CHUNKS: usize = 256;
const MAXIMUM_AGREEMENT_BODY_BYTES: usize = 256 * 1024;
#[cfg(rithmic_kit)]
const MAXIMUM_FRAME_BYTES: usize = 1024 * 1024;
#[cfg(rithmic_kit)]
const MAXIMUM_FIELD_BYTES: usize = 1024;

/// Outbound request accepted only on an authenticated Repository-plant session.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum RepositoryPlantRequest<'a> {
    ListUnacceptedAgreements,
    ShowAgreement {
        agreement_id: &'a str,
    },
    AcceptAgreement {
        agreement_id: &'a str,
        market_data_usage_capacity: Option<&'a str>,
    },
    SetMarketDataSelfCertStatus {
        agreement_id: &'a str,
        market_data_usage_capacity: &'a str,
    },
}

impl fmt::Debug for RepositoryPlantRequest<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ListUnacceptedAgreements => {
                formatter.write_str("RepositoryPlantRequest::ListUnacceptedAgreements")
            }
            Self::ShowAgreement { .. } => {
                formatter.write_str("RepositoryPlantRequest::ShowAgreement")
            }
            Self::AcceptAgreement { .. } => {
                formatter.write_str("RepositoryPlantRequest::AcceptAgreement")
            }
            Self::SetMarketDataSelfCertStatus { .. } => {
                formatter.write_str("RepositoryPlantRequest::SetMarketDataSelfCertStatus")
            }
        }
    }
}

/// One pending agreement listed by `ResponseListUnacceptedAgreements`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnacceptedAgreementSummary {
    pub agreement_id: String,
    pub title: String,
    pub acceptance_request: Option<String>,
}

/// One streamed chunk returned by `ResponseShowAgreement`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgreementBodyChunk {
    pub agreement_id: Option<String>,
    pub title: Option<String>,
    pub plain_text: Option<Vec<u8>>,
    pub html: Option<Vec<u8>>,
    pub mandatory: Option<bool>,
    pub acceptance_request: Option<String>,
}

/// Decoded Repository-plant response frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecodedRepositoryMessage {
    UnacceptedAgreement(UnacceptedAgreementSummary),
    UnacceptedAgreementsComplete {
        accepted: bool,
    },
    AgreementChunk(AgreementBodyChunk),
    AgreementComplete {
        accepted: bool,
    },
    AcceptAgreement {
        accepted: bool,
    },
    SetMarketDataSelfCertStatus {
        accepted: bool,
    },
    /// Handler frame carrying `rp_code` 7 ("no data") with no payload row.
    NoData,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AgreementRequirement {
    Acceptance,
    UsageCapacity,
    SelfCertification,
}
impl AgreementRequirement {
    fn classify(title: &str, request: Option<&str>, body: &str) -> Self {
        if indicates_self_certification(title, request, body) {
            Self::SelfCertification
        } else if indicates_usage_capacity_required(title, request) {
            Self::UsageCapacity
        } else {
            Self::Acceptance
        }
    }
}

/// Full agreement assembled from `ResponseListUnacceptedAgreements` and
/// `ResponseShowAgreement` frames.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RithmicAgreementDocument {
    pub id: String,
    pub title: String,
    pub body: String,
    pub mandatory: bool,
    requirement: AgreementRequirement,
}

impl RithmicAgreementDocument {
    #[must_use]
    pub fn requires_usage_capacity(&self) -> bool {
        self.requirement != AgreementRequirement::Acceptance
    }

    #[must_use]
    pub fn is_self_certification(&self) -> bool {
        self.requirement == AgreementRequirement::SelfCertification
    }

    /// Projects into the provider-neutral SPI representation for UI display.
    #[must_use]
    pub fn into_pending_agreement(self) -> PendingAgreement {
        let requires_usage_capacity = self.requires_usage_capacity();
        PendingAgreement {
            id: self.id,
            title: self.title,
            body: self.body,
            url: Some(RITHMIC_WEB_AGREEMENTS_URL.to_string()),
            mandatory: self.mandatory,
            requires_usage_capacity,
        }
    }
}

fn append_agreement_bytes(
    body: &mut Vec<u8>,
    chunk: Option<Vec<u8>>,
) -> Result<(), RithmicSessionError> {
    if let Some(bytes) = chunk {
        if body.len().saturating_add(bytes.len()) > MAXIMUM_AGREEMENT_BODY_BYTES {
            return Err(RithmicSessionError::Protocol);
        }
        body.extend_from_slice(&bytes);
    }
    Ok(())
}

/// Wire string expected by Rithmic for `market_data_usage_capacity`.
#[must_use]
pub const fn usage_capacity_wire_value(capacity: MarketDataUsageCapacity) -> &'static str {
    match capacity {
        MarketDataUsageCapacity::NonProfessional => "Non-Professional",
        MarketDataUsageCapacity::Professional => "Professional",
    }
}

/// Ephemeral authenticated Repository-plant connection.
pub struct RithmicRepositoryConnection {
    connection: AuthenticatedConnection,
}

impl fmt::Debug for RithmicRepositoryConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RithmicRepositoryConnection")
            .field("heartbeat_interval", &self.connection.heartbeat_interval())
            .finish_non_exhaustive()
    }
}

impl RithmicRepositoryConnection {
    pub(crate) const fn new(connection: AuthenticatedConnection) -> Self {
        Self { connection }
    }

    /// Lists all unaccepted agreements for the signed-in user.
    ///
    /// # Errors
    /// Returns a redacted protocol, transport, rejection, or deadline failure.
    pub fn list_unaccepted_agreements(
        &mut self,
    ) -> Result<Vec<UnacceptedAgreementSummary>, RithmicSessionError> {
        self.connection.send(OutboundRequest::Repository(
            RepositoryPlantRequest::ListUnacceptedAgreements,
        ))?;
        let deadline = Instant::now() + self.connection.limits().response_timeout;
        let mut items = Vec::new();
        loop {
            match self.read_repository_message(deadline)? {
                DecodedRepositoryMessage::NoData => {}
                DecodedRepositoryMessage::UnacceptedAgreement(item) => {
                    if items.len() >= MAXIMUM_PENDING_AGREEMENTS {
                        return Err(RithmicSessionError::Protocol);
                    }
                    if !items.iter().any(|existing: &UnacceptedAgreementSummary| {
                        existing.agreement_id == item.agreement_id
                    }) {
                        items.push(item);
                    }
                }
                DecodedRepositoryMessage::UnacceptedAgreementsComplete { accepted: true } => {
                    return Ok(items);
                }
                DecodedRepositoryMessage::UnacceptedAgreementsComplete { accepted: false } => {
                    return Err(RithmicSessionError::RequestRejected);
                }
                _ => return Err(RithmicSessionError::UnexpectedMessage),
            }
        }
    }

    /// Streams and assembles the full document for one agreement ID.
    ///
    /// # Errors
    /// Returns a redacted protocol, transport, rejection, or deadline failure.
    pub fn show_agreement(
        &mut self,
        summary: &UnacceptedAgreementSummary,
    ) -> Result<RithmicAgreementDocument, RithmicSessionError> {
        self.connection.send(OutboundRequest::Repository(
            RepositoryPlantRequest::ShowAgreement {
                agreement_id: &summary.agreement_id,
            },
        ))?;
        let deadline = Instant::now() + self.connection.limits().response_timeout;
        let mut title = summary.title.clone();
        let mut mandatory = true;
        let mut acceptance_request = summary.acceptance_request.clone();
        let mut plain_bytes = Vec::new();
        let mut html_bytes = Vec::new();
        let mut chunks = 0_usize;

        loop {
            match self.read_repository_message(deadline)? {
                DecodedRepositoryMessage::NoData => {}
                DecodedRepositoryMessage::AgreementChunk(chunk) => {
                    chunks = chunks.saturating_add(1);
                    if chunks > MAXIMUM_AGREEMENT_CHUNKS {
                        return Err(RithmicSessionError::Protocol);
                    }
                    if let Some(chunk_id) = chunk.agreement_id.as_deref()
                        && chunk_id != summary.agreement_id
                    {
                        return Err(RithmicSessionError::Protocol);
                    }
                    if let Some(chunk_title) = chunk.title
                        && !chunk_title.trim().is_empty()
                    {
                        title = chunk_title;
                    }
                    if let Some(flag) = chunk.mandatory {
                        mandatory = flag;
                    }
                    if let Some(request) = chunk.acceptance_request {
                        acceptance_request = Some(request);
                    }
                    append_agreement_bytes(&mut plain_bytes, chunk.plain_text)?;
                    append_agreement_bytes(&mut html_bytes, chunk.html)?;
                }
                DecodedRepositoryMessage::AgreementComplete { accepted: true } => break,
                DecodedRepositoryMessage::AgreementComplete { accepted: false } => {
                    return Err(RithmicSessionError::RequestRejected);
                }
                _ => return Err(RithmicSessionError::UnexpectedMessage),
            }
        }

        let body = if !plain_bytes.is_empty() {
            String::from_utf8_lossy(&plain_bytes).trim().to_string()
        } else if !html_bytes.is_empty() {
            html_to_plain_text(&String::from_utf8_lossy(&html_bytes))
        } else {
            String::new()
        };
        let requirement =
            AgreementRequirement::classify(&title, acceptance_request.as_deref(), &body);

        Ok(RithmicAgreementDocument {
            id: summary.agreement_id.clone(),
            title,
            body,
            mandatory,
            requirement,
        })
    }

    /// Submits explicit user acceptance of one agreement.
    ///
    /// # Errors
    /// Returns a redacted protocol, transport, rejection, or deadline failure.
    pub fn accept_agreement(
        &mut self,
        agreement_id: &str,
        usage_capacity: Option<MarketDataUsageCapacity>,
    ) -> Result<(), RithmicSessionError> {
        self.connection.send(OutboundRequest::Repository(
            RepositoryPlantRequest::AcceptAgreement {
                agreement_id,
                market_data_usage_capacity: usage_capacity.map(usage_capacity_wire_value),
            },
        ))?;
        let deadline = Instant::now() + self.connection.limits().response_timeout;
        match self.read_repository_message(deadline)? {
            DecodedRepositoryMessage::AcceptAgreement { accepted: true } => Ok(()),
            DecodedRepositoryMessage::AcceptAgreement { accepted: false } => {
                Err(RithmicSessionError::RequestRejected)
            }
            _ => Err(RithmicSessionError::UnexpectedMessage),
        }
    }

    /// Submits explicit market-data self-certification subscriber capacity.
    ///
    /// # Errors
    /// Returns a redacted protocol, transport, rejection, or deadline failure.
    pub fn set_market_data_self_cert_status(
        &mut self,
        agreement_id: &str,
        usage_capacity: MarketDataUsageCapacity,
    ) -> Result<(), RithmicSessionError> {
        self.connection.send(OutboundRequest::Repository(
            RepositoryPlantRequest::SetMarketDataSelfCertStatus {
                agreement_id,
                market_data_usage_capacity: usage_capacity_wire_value(usage_capacity),
            },
        ))?;
        let deadline = Instant::now() + self.connection.limits().response_timeout;
        match self.read_repository_message(deadline)? {
            DecodedRepositoryMessage::SetMarketDataSelfCertStatus { accepted: true } => Ok(()),
            DecodedRepositoryMessage::SetMarketDataSelfCertStatus { accepted: false } => {
                Err(RithmicSessionError::RequestRejected)
            }
            _ => Err(RithmicSessionError::UnexpectedMessage),
        }
    }

    /// Logs out and closes the ephemeral Repository-plant connection cleanly.
    ///
    /// # Errors
    /// Returns a redacted protocol or transport failure if logout was not confirmed.
    pub fn close(self) -> Result<(), RithmicSessionError> {
        self.connection.close()
    }

    fn read_repository_message(
        &mut self,
        deadline: Instant,
    ) -> Result<DecodedRepositoryMessage, RithmicSessionError> {
        let backend = RithmicProtocolBackend::detected();
        loop {
            let frame = self.connection.read_frame_until(deadline)?;
            match backend.decode_control(&frame) {
                Ok(DecodedControlMessage::Heartbeat { .. }) => continue,
                Ok(DecodedControlMessage::ForcedLogout | DecodedControlMessage::Reject) => {
                    return Err(RithmicSessionError::RequestRejected);
                }
                Ok(_) => return Err(RithmicSessionError::UnexpectedMessage),
                Err(ProtocolError::UnsupportedTemplate(_)) => {}
                Err(error) => return Err(map_protocol_error(error)),
            }
            return backend
                .decode_repository(&frame)
                .map_err(map_protocol_error);
        }
    }
}

fn indicates_self_certification(title: &str, acceptance_request: Option<&str>, body: &str) -> bool {
    let haystack = [
        title.to_ascii_lowercase(),
        acceptance_request.unwrap_or_default().to_ascii_lowercase(),
    ];
    if haystack.iter().any(|text| {
        text.contains("self-cert")
            || text.contains("self cert")
            || text.contains("self certification")
            || text.contains("market data usage capacity")
    }) {
        return true;
    }
    let lower_body = body.to_ascii_lowercase();
    lower_body.contains("non-professional")
        && lower_body.contains("professional")
        && (lower_body.contains("self-certification") || lower_body.contains("subscriber status"))
}

fn indicates_usage_capacity_required(title: &str, acceptance_request: Option<&str>) -> bool {
    let check = |text: &str| {
        let lower = text.to_ascii_lowercase();
        lower.contains("non-professional")
            || lower.contains("usage capacity")
            || lower.contains("market data")
                && (lower.contains("subscriber")
                    || lower.contains("self-cert")
                    || lower.contains("self cert")
                    || lower.contains("cme"))
    };
    acceptance_request.is_some_and(check) || check(title)
}

/// Converts HTML agreement content into readable plain text with clean
/// paragraph breaks when the provider supplies only `agreement_html`.
#[must_use]
pub(crate) fn html_to_plain_text(html: &str) -> String {
    let mut output = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut in_style_or_script = false;
    let mut tag_buffer = String::new();

    for ch in html.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let tag = tag_buffer.trim().to_ascii_lowercase();
                let tag_name = tag.split_whitespace().next().unwrap_or("");
                match tag_name {
                    "style" | "script" | "head" => in_style_or_script = true,
                    "/style" | "/script" | "/head" => in_style_or_script = false,
                    "br" | "br/" | "/p" | "/div" | "/li" | "/tr" | "/h1" | "/h2" | "/h3"
                    | "/h4" | "/h5" | "/h6" => {
                        if !in_style_or_script {
                            output.push('\n');
                        }
                    }
                    "li" if !in_style_or_script => {
                        if !output.ends_with('\n') && !output.is_empty() {
                            output.push('\n');
                        }
                        output.push_str("• ");
                    }
                    _ => {}
                }
                tag_buffer.clear();
            } else {
                tag_buffer.push(ch);
            }
            continue;
        }
        if ch == '<' {
            in_tag = true;
            tag_buffer.clear();
            continue;
        }
        if !in_style_or_script {
            output.push(ch);
        }
    }

    let decoded = decode_html_entities(&output);
    let mut normalized = String::with_capacity(decoded.len());
    let mut blank_run = 0_usize;
    for line in decoded.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            blank_run = blank_run.saturating_add(1);
            if blank_run == 1 && !normalized.is_empty() {
                normalized.push('\n');
            }
        } else {
            blank_run = 0;
            if !normalized.is_empty() {
                normalized.push('\n');
            }
            normalized.push_str(trimmed);
        }
    }
    normalized
}

fn decode_html_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

#[cfg(rithmic_kit)]
pub(crate) fn encode(request: RepositoryPlantRequest<'_>) -> Result<Vec<u8>, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    match request {
        RepositoryPlantRequest::ListUnacceptedAgreements => {
            Ok(rti::RequestListUnacceptedAgreements {
                template_id: LIST_UNACCEPTED_AGREEMENTS_REQUEST,
                user_msg: Vec::new(),
            }
            .encode_to_vec())
        }
        RepositoryPlantRequest::ShowAgreement { agreement_id } => {
            validate_field("agreement_id", agreement_id)?;
            Ok(rti::RequestShowAgreement {
                template_id: SHOW_AGREEMENT_REQUEST,
                user_msg: Vec::new(),
                agreement_id: Some(agreement_id.to_string()),
            }
            .encode_to_vec())
        }
        RepositoryPlantRequest::AcceptAgreement {
            agreement_id,
            market_data_usage_capacity,
        } => {
            validate_field("agreement_id", agreement_id)?;
            if let Some(capacity) = market_data_usage_capacity {
                validate_field("market_data_usage_capacity", capacity)?;
            }
            Ok(rti::RequestAcceptAgreement {
                template_id: ACCEPT_AGREEMENT_REQUEST,
                user_msg: Vec::new(),
                agreement_id: Some(agreement_id.to_string()),
                market_data_usage_capacity: market_data_usage_capacity.map(str::to_string),
            }
            .encode_to_vec())
        }
        RepositoryPlantRequest::SetMarketDataSelfCertStatus {
            agreement_id,
            market_data_usage_capacity,
        } => {
            validate_field("agreement_id", agreement_id)?;
            validate_field("market_data_usage_capacity", market_data_usage_capacity)?;
            Ok(rti::RequestSetRithmicMrktDataSelfCertStatus {
                template_id: SET_MARKET_DATA_SELF_CERT_REQUEST,
                user_msg: Vec::new(),
                agreement_id: Some(agreement_id.to_string()),
                market_data_usage_capacity: Some(market_data_usage_capacity.to_string()),
            }
            .encode_to_vec())
        }
    }
}

#[cfg(rithmic_kit)]
pub(crate) fn decode(frame: &[u8]) -> Result<DecodedRepositoryMessage, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    if frame.len() > MAXIMUM_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            requested: frame.len(),
            maximum: MAXIMUM_FRAME_BYTES,
        });
    }
    let base = rti::MessageType::decode(frame).map_err(|_| ProtocolError::Decode)?;
    match base.template_id {
        LIST_UNACCEPTED_AGREEMENTS_RESPONSE => decode_list_unaccepted(frame),
        SHOW_AGREEMENT_RESPONSE => decode_show_agreement(frame),
        ACCEPT_AGREEMENT_RESPONSE => decode_accept_agreement(frame),
        SET_MARKET_DATA_SELF_CERT_RESPONSE => decode_set_self_cert(frame),
        template => Err(ProtocolError::UnsupportedTemplate(template)),
    }
}

#[cfg(not(rithmic_kit))]
pub(crate) fn decode(_frame: &[u8]) -> Result<DecodedRepositoryMessage, ProtocolError> {
    Err(ProtocolError::KitUnavailable)
}

#[cfg(rithmic_kit)]
fn decode_list_unaccepted(frame: &[u8]) -> Result<DecodedRepositoryMessage, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    let message =
        rti::ResponseListUnacceptedAgreements::decode(frame).map_err(|_| ProtocolError::Decode)?;
    validate_codes(&message.rq_handler_rp_code, &message.rp_code)?;
    match (
        !message.rp_code.is_empty(),
        !message.rq_handler_rp_code.is_empty(),
    ) {
        (false, true) => {
            if is_no_data(&message.rq_handler_rp_code) && message.agreement_id.is_none() {
                return Ok(DecodedRepositoryMessage::NoData);
            }
            if !accepted(&message.rq_handler_rp_code) {
                aeris_observability::diagnostic!(
                    "Aeris Rithmic repository list_unaccepted_agreements handler rejected (template 501): rq_handler_rp_code={:?}",
                    message.rq_handler_rp_code
                );
                return Err(ProtocolError::RejectedDataFrame);
            }
            let agreement_id = required_string("agreement_id", message.agreement_id)?;
            let title = optional_string("agreement_title", message.agreement_title)?
                .unwrap_or_else(|| agreement_id.clone());
            let acceptance_request = optional_string(
                "agreement_acceptance_request",
                message.agreement_acceptance_request,
            )?;
            Ok(DecodedRepositoryMessage::UnacceptedAgreement(
                UnacceptedAgreementSummary {
                    agreement_id,
                    title,
                    acceptance_request,
                },
            ))
        }
        (true, false) => {
            // Rithmic returns rp_code "7" ("no data") when zero unaccepted
            // agreements exist; treat both "0" and "7" as a clean completion.
            let ok = accepted(&message.rp_code) || is_no_data(&message.rp_code);
            if !ok {
                aeris_observability::diagnostic!(
                    "Aeris Rithmic repository list_unaccepted_agreements rejected (template 501): rp_code={:?}",
                    message.rp_code
                );
            }
            Ok(DecodedRepositoryMessage::UnacceptedAgreementsComplete { accepted: ok })
        }
        _ => Err(ProtocolError::ResponseCodeShape),
    }
}

#[cfg(rithmic_kit)]
fn decode_show_agreement(frame: &[u8]) -> Result<DecodedRepositoryMessage, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    let message = rti::ResponseShowAgreement::decode(frame).map_err(|_| ProtocolError::Decode)?;
    validate_codes(&message.rq_handler_rp_code, &message.rp_code)?;
    match (
        !message.rp_code.is_empty(),
        !message.rq_handler_rp_code.is_empty(),
    ) {
        (false, true) => {
            if is_no_data(&message.rq_handler_rp_code)
                && message.agreement.is_none()
                && message.agreement_html.is_none()
            {
                return Ok(DecodedRepositoryMessage::NoData);
            }
            if !accepted(&message.rq_handler_rp_code) {
                aeris_observability::diagnostic!(
                    "Aeris Rithmic repository show_agreement handler rejected (template 507): rq_handler_rp_code={:?}",
                    message.rq_handler_rp_code
                );
                return Err(ProtocolError::RejectedDataFrame);
            }
            let agreement_id = optional_string("agreement_id", message.agreement_id)?;
            let title = optional_string("agreement_title", message.agreement_title)?;
            let mandatory =
                optional_string("agreement_mandatory_flag", message.agreement_mandatory_flag)?
                    .map(|flag| parse_mandatory_flag(&flag));
            let acceptance_request = optional_string(
                "agreement_acceptance_request",
                message.agreement_acceptance_request,
            )?;
            let plain_text = message.agreement.filter(|bytes| !bytes.is_empty());
            let html = message.agreement_html.filter(|bytes| !bytes.is_empty());
            Ok(DecodedRepositoryMessage::AgreementChunk(
                AgreementBodyChunk {
                    agreement_id,
                    title,
                    plain_text,
                    html,
                    mandatory,
                    acceptance_request,
                },
            ))
        }
        (true, false) => {
            let ok = accepted(&message.rp_code) || is_no_data(&message.rp_code);
            if !ok {
                aeris_observability::diagnostic!(
                    "Aeris Rithmic repository show_agreement rejected (template 507): rp_code={:?}",
                    message.rp_code
                );
            }
            Ok(DecodedRepositoryMessage::AgreementComplete { accepted: ok })
        }
        _ => Err(ProtocolError::ResponseCodeShape),
    }
}

#[cfg(rithmic_kit)]
fn decode_accept_agreement(frame: &[u8]) -> Result<DecodedRepositoryMessage, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    let message = rti::ResponseAcceptAgreement::decode(frame).map_err(|_| ProtocolError::Decode)?;
    validate_codes(&[], &message.rp_code)?;
    if message.rp_code.is_empty() {
        return Err(ProtocolError::ResponseCodeShape);
    }
    let ok = accepted(&message.rp_code);
    if !ok {
        aeris_observability::diagnostic!(
            "Aeris Rithmic repository accept_agreement rejected (template 505): rp_code={:?}",
            message.rp_code
        );
    }
    Ok(DecodedRepositoryMessage::AcceptAgreement { accepted: ok })
}

#[cfg(rithmic_kit)]
fn decode_set_self_cert(frame: &[u8]) -> Result<DecodedRepositoryMessage, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    let message = rti::ResponseSetRithmicMrktDataSelfCertStatus::decode(frame)
        .map_err(|_| ProtocolError::Decode)?;
    validate_codes(&[], &message.rp_code)?;
    if message.rp_code.is_empty() {
        return Err(ProtocolError::ResponseCodeShape);
    }
    let ok = accepted(&message.rp_code);
    if !ok {
        aeris_observability::diagnostic!(
            "Aeris Rithmic repository set_market_data_self_cert_status rejected (template 509): rp_code={:?}",
            message.rp_code
        );
    }
    Ok(DecodedRepositoryMessage::SetMarketDataSelfCertStatus { accepted: ok })
}

#[cfg(rithmic_kit)]
fn parse_mandatory_flag(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "n" | "no" | "false" | "0" | "optional"
    )
}

#[cfg(rithmic_kit)]
fn validate_codes(
    handler_codes: &[String],
    terminal_codes: &[String],
) -> Result<(), ProtocolError> {
    validate_code_field("rq_handler_rp_code", handler_codes)?;
    validate_code_field("rp_code", terminal_codes)
}

#[cfg(rithmic_kit)]
fn validate_code_field(field: &'static str, codes: &[String]) -> Result<(), ProtocolError> {
    match codes {
        [] => Ok(()),
        [code] if code.parse::<u32>().is_ok() => validate_field(field, code),
        [code, detail] if code.parse::<u32>().is_ok_and(|value| value > 0) => {
            validate_field(field, code)?;
            validate_field(field, detail)
        }
        _ => Err(ProtocolError::ResponseCodeShape),
    }
}

#[cfg(rithmic_kit)]
fn accepted(codes: &[String]) -> bool {
    codes.len() == 1 && codes[0] == "0"
}

#[cfg(rithmic_kit)]
fn is_no_data(codes: &[String]) -> bool {
    codes.first().is_some_and(|code| code == "7")
}

#[cfg(rithmic_kit)]
fn required_string(field: &'static str, value: Option<String>) -> Result<String, ProtocolError> {
    let value = value.ok_or(ProtocolError::MissingField(field))?;
    validate_field(field, &value)?;
    Ok(value)
}

#[cfg(rithmic_kit)]
fn optional_string(
    field: &'static str,
    value: Option<String>,
) -> Result<Option<String>, ProtocolError> {
    let value = value.filter(|value| !value.is_empty());
    if let Some(value) = &value {
        validate_field(field, value)?;
    }
    Ok(value)
}

#[cfg(rithmic_kit)]
fn validate_field(field: &'static str, value: &str) -> Result<(), ProtocolError> {
    if value.is_empty() {
        return Err(ProtocolError::EmptyField(field));
    }
    if value.len() > MAXIMUM_FIELD_BYTES {
        return Err(ProtocolError::FieldTooLong {
            field,
            maximum: MAXIMUM_FIELD_BYTES,
        });
    }
    if value.chars().any(char::is_control) {
        return Err(ProtocolError::ControlCharacter(field));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_to_plain_text_strips_tags_and_preserves_paragraphs() {
        let html = "<html><head><style>body{color:red}</style></head><body><h1>CME Agreement</h1><p>Line &amp; 1</p><ul><li>Non-Professional</li><li>Professional</li></ul></body></html>";
        assert_eq!(
            html_to_plain_text(html),
            "CME Agreement\nLine & 1\n• Non-Professional\n• Professional"
        );
    }

    #[test]
    fn usage_capacity_wire_values_match_rithmic_protocol() {
        assert_eq!(
            usage_capacity_wire_value(MarketDataUsageCapacity::NonProfessional),
            "Non-Professional"
        );
        assert_eq!(
            usage_capacity_wire_value(MarketDataUsageCapacity::Professional),
            "Professional"
        );
    }

    #[cfg(rithmic_kit)]
    #[test]
    fn encodes_repository_agreement_requests() {
        use crate::{RithmicPlant, RithmicProtocolCodec, generated::rti};
        use prost::Message;

        let list_req =
            OutboundRequest::Repository(RepositoryPlantRequest::ListUnacceptedAgreements);
        assert!(list_req.permitted_on(RithmicPlant::Repository));
        assert!(!list_req.permitted_on(RithmicPlant::Ticker));
        assert!(!list_req.permitted_on(RithmicPlant::Order));

        let encoded_list = RithmicProtocolCodec::encode(list_req).expect("list encodes");
        let decoded_list_req =
            rti::RequestListUnacceptedAgreements::decode(encoded_list.as_bytes())
                .expect("list decodes");
        assert_eq!(
            decoded_list_req.template_id,
            LIST_UNACCEPTED_AGREEMENTS_REQUEST
        );

        let encoded_accept = RithmicProtocolCodec::encode(OutboundRequest::Repository(
            RepositoryPlantRequest::AcceptAgreement {
                agreement_id: "cme-md-1",
                market_data_usage_capacity: Some("Non-Professional"),
            },
        ))
        .expect("accept encodes");
        let decoded_accept_req =
            rti::RequestAcceptAgreement::decode(encoded_accept.as_bytes()).expect("accept decodes");
        assert_eq!(decoded_accept_req.template_id, ACCEPT_AGREEMENT_REQUEST);
        assert_eq!(decoded_accept_req.agreement_id.as_deref(), Some("cme-md-1"));
        assert_eq!(
            decoded_accept_req.market_data_usage_capacity.as_deref(),
            Some("Non-Professional")
        );

        let encoded_self_cert = RithmicProtocolCodec::encode(OutboundRequest::Repository(
            RepositoryPlantRequest::SetMarketDataSelfCertStatus {
                agreement_id: "cme-md-1",
                market_data_usage_capacity: "Professional",
            },
        ))
        .expect("self-cert encodes");
        let decoded_self_cert =
            rti::RequestSetRithmicMrktDataSelfCertStatus::decode(encoded_self_cert.as_bytes())
                .expect("self-cert decodes");
        assert_eq!(
            decoded_self_cert.template_id,
            SET_MARKET_DATA_SELF_CERT_REQUEST
        );
        assert_eq!(
            decoded_self_cert.market_data_usage_capacity.as_deref(),
            Some("Professional")
        );
    }

    #[cfg(rithmic_kit)]
    #[test]
    fn decodes_repository_agreement_responses() {
        use crate::{RithmicProtocolCodec, generated::rti};
        use prost::Message;

        let list_item = rti::ResponseListUnacceptedAgreements {
            template_id: LIST_UNACCEPTED_AGREEMENTS_RESPONSE,
            rq_handler_rp_code: vec!["0".to_string()],
            agreement_id: Some("cme-md-1".to_string()),
            agreement_title: Some("CME Market Data Self-Certification".to_string()),
            agreement_acceptance_request: Some("Market Data Usage Capacity".to_string()),
            ..Default::default()
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_repository(&list_item).expect("item decodes"),
            DecodedRepositoryMessage::UnacceptedAgreement(UnacceptedAgreementSummary {
                agreement_id: "cme-md-1".to_string(),
                title: "CME Market Data Self-Certification".to_string(),
                acceptance_request: Some("Market Data Usage Capacity".to_string()),
            })
        );

        let show_chunk = rti::ResponseShowAgreement {
            template_id: SHOW_AGREEMENT_RESPONSE,
            rq_handler_rp_code: vec!["0".to_string()],
            agreement_id: Some("cme-md-1".to_string()),
            agreement_title: Some("CME Market Data Self-Certification".to_string()),
            agreement: Some(b"Full agreement text".to_vec()),
            agreement_mandatory_flag: Some("Y".to_string()),
            ..Default::default()
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_repository(&show_chunk).expect("chunk decodes"),
            DecodedRepositoryMessage::AgreementChunk(AgreementBodyChunk {
                agreement_id: Some("cme-md-1".to_string()),
                title: Some("CME Market Data Self-Certification".to_string()),
                plain_text: Some(b"Full agreement text".to_vec()),
                html: None,
                mandatory: Some(true),
                acceptance_request: None,
            })
        );

        let accept_ok = rti::ResponseAcceptAgreement {
            template_id: ACCEPT_AGREEMENT_RESPONSE,
            rp_code: vec!["0".to_string()],
            ..Default::default()
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_repository(&accept_ok).expect("accept reply decodes"),
            DecodedRepositoryMessage::AcceptAgreement { accepted: true }
        );

        let self_cert_err = rti::ResponseSetRithmicMrktDataSelfCertStatus {
            template_id: SET_MARKET_DATA_SELF_CERT_RESPONSE,
            rp_code: vec!["7".to_string(), "rejected".to_string()],
            ..Default::default()
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_repository(&self_cert_err)
                .expect("self-cert rejection decodes"),
            DecodedRepositoryMessage::SetMarketDataSelfCertStatus { accepted: false }
        );
    }
}

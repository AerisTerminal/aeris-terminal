use crate::ProtocolError;

#[cfg(rithmic_kit)]
const MAX_FRAME_BYTES: usize = 1024 * 1024;
#[cfg(rithmic_kit)]
const MAX_FIELD_BYTES: usize = 256;
#[cfg(rithmic_kit)]
const MAX_TICK_KEYS: usize = 10_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BarIdentity {
    pub symbol: String,
    pub exchange: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ohlc {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodedTimeBarType {
    Second,
    Minute,
    Daily,
    Weekly,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecodedTimeBar {
    pub identity: BarIdentity,
    pub bar_type: DecodedTimeBarType,
    pub period: String,
    pub marker_seconds: i32,
    pub ohlc: Ohlc,
    pub trades: Option<u64>,
    pub volume: Option<u64>,
    pub bid_volume: Option<u64>,
    pub ask_volume: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TickBarKey {
    pub sequence: String,
    pub seconds: i32,
    pub microseconds: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecodedTickBar {
    pub identity: BarIdentity,
    pub trades_per_bar: String,
    pub keys: Vec<TickBarKey>,
    pub ohlc: Ohlc,
    pub trades: Option<u64>,
    pub volume: Option<u64>,
    pub bid_volume: Option<u64>,
    pub ask_volume: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayKind {
    Time,
    Tick,
}

/// Whether a bar came from a live subscription or a replay response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistorySource {
    Live,
    Replay,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DecodedHistoryMessage {
    TimeBar {
        source: HistorySource,
        bar: DecodedTimeBar,
    },
    TickBar {
        source: HistorySource,
        bar: DecodedTickBar,
    },
    ReplayComplete {
        kind: ReplayKind,
        accepted: bool,
    },
}

#[cfg(rithmic_kit)]
pub(crate) fn decode(frame: &[u8]) -> Result<DecodedHistoryMessage, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    bound_frame(frame)?;
    match rti::MessageType::decode(frame)
        .map_err(|_| ProtocolError::Decode)?
        .template_id
    {
        203 => decode_time_replay(frame),
        207 => decode_tick_replay(frame),
        250 => decode_live_time(frame),
        251 => decode_live_tick(frame),
        template => Err(ProtocolError::UnsupportedTemplate(template)),
    }
}

#[cfg(not(rithmic_kit))]
pub(crate) fn decode(_frame: &[u8]) -> Result<DecodedHistoryMessage, ProtocolError> {
    Err(ProtocolError::KitUnavailable)
}

#[cfg(rithmic_kit)]
fn decode_time_replay(frame: &[u8]) -> Result<DecodedHistoryMessage, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    let message = rti::ResponseTimeBarReplay::decode(frame).map_err(|_| ProtocolError::Decode)?;
    let decoded = time_replay_message(message);
    if let Err(error) = &decoded {
        report_unaccepted_time_replay(frame, error);
    }
    decoded
}

#[cfg(rithmic_kit)]
fn time_replay_message(
    message: crate::generated::rti::ResponseTimeBarReplay,
) -> Result<DecodedHistoryMessage, ProtocolError> {
    validate_codes(
        &message.user_msg,
        &message.rq_handler_rp_code,
        &message.rp_code,
    )?;
    match code_shape(&message.rq_handler_rp_code, &message.rp_code)? {
        CodeShape::Terminal(accepted) => Ok(DecodedHistoryMessage::ReplayComplete {
            kind: ReplayKind::Time,
            accepted,
        }),
        CodeShape::Data => Ok(DecodedHistoryMessage::TimeBar {
            source: HistorySource::Replay,
            bar: time_bar(
                BarFields {
                    symbol: message.symbol,
                    exchange: message.exchange,
                    bar_type: message.r#type,
                    prices: [
                        message.open_price,
                        message.high_price,
                        message.low_price,
                        message.close_price,
                    ],
                    trades: message.num_trades,
                    volume: message.volume,
                    bid_volume: message.bid_volume,
                    ask_volume: message.ask_volume,
                },
                message.period,
                message.marker,
            )?,
        }),
    }
}

/// The most response codes, and characters of each, an unaccepted reply reports.
#[cfg(rithmic_kit)]
const REPORTED_CODES: usize = 4;
#[cfg(rithmic_kit)]
const REPORTED_CODE_CHARS: usize = 64;

/// What an unaccepted replay reply carried: its response codes with their
/// provider text, and which bar fields were present. Prices, volumes and
/// identities are never reported.
#[cfg(rithmic_kit)]
struct UnacceptedReply<'a> {
    template: i32,
    handler: &'a [String],
    terminal: &'a [String],
    user_messages: usize,
    fields: &'a [(&'static str, bool)],
}

#[cfg(rithmic_kit)]
fn report_unaccepted_time_replay(frame: &[u8], error: &ProtocolError) {
    use crate::generated::rti;
    use prost::Message;

    let Ok(message) = rti::ResponseTimeBarReplay::decode(frame) else {
        return;
    };
    report_unaccepted_reply(
        error,
        &UnacceptedReply {
            template: message.template_id,
            handler: &message.rq_handler_rp_code,
            terminal: &message.rp_code,
            user_messages: message.user_msg.len(),
            fields: &[
                ("symbol", message.symbol.is_some()),
                ("exchange", message.exchange.is_some()),
                ("type", message.r#type.is_some()),
                ("period", message.period.is_some()),
                ("marker", message.marker.is_some()),
                ("open", message.open_price.is_some()),
                ("high", message.high_price.is_some()),
                ("low", message.low_price.is_some()),
                ("close", message.close_price.is_some()),
                ("num_trades", message.num_trades.is_some()),
                ("volume", message.volume.is_some()),
                ("bid_volume", message.bid_volume.is_some()),
                ("ask_volume", message.ask_volume.is_some()),
            ],
        },
    );
}

#[cfg(rithmic_kit)]
fn report_unaccepted_tick_replay(frame: &[u8], error: &ProtocolError) {
    use crate::generated::rti;
    use prost::Message;

    let Ok(message) = rti::ResponseTickBarReplay::decode(frame) else {
        return;
    };
    report_unaccepted_reply(
        error,
        &UnacceptedReply {
            template: message.template_id,
            handler: &message.rq_handler_rp_code,
            terminal: &message.rp_code,
            user_messages: message.user_msg.len(),
            fields: &[
                ("symbol", message.symbol.is_some()),
                ("exchange", message.exchange.is_some()),
                ("type", message.r#type.is_some()),
                ("sub_type", message.sub_type.is_some()),
                ("type_specifier", message.type_specifier.is_some()),
                ("data_bar_seq_num", !message.data_bar_seq_num.is_empty()),
                ("data_bar_ssboe", !message.data_bar_ssboe.is_empty()),
                ("data_bar_usecs", !message.data_bar_usecs.is_empty()),
                ("open", message.open_price.is_some()),
                ("high", message.high_price.is_some()),
                ("low", message.low_price.is_some()),
                ("close", message.close_price.is_some()),
                ("num_trades", message.num_trades.is_some()),
                ("volume", message.volume.is_some()),
                ("bid_volume", message.bid_volume.is_some()),
                ("ask_volume", message.ask_volume.is_some()),
            ],
        },
    );
}

#[cfg(rithmic_kit)]
fn report_unaccepted_reply(error: &ProtocolError, reply: &UnacceptedReply<'_>) {
    let present = reply
        .fields
        .iter()
        .filter(|(_, present)| *present)
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(",");
    aeris_observability::diagnostic!(
        "Rithmic replay reply {} unaccepted ({error:?}): rq_handler_rp_code={} rp_code={} user_msg={} fields=[{present}]",
        reply.template,
        reported_codes(reply.handler),
        reported_codes(reply.terminal),
        reply.user_messages,
    );
}

#[cfg(rithmic_kit)]
fn reported_codes(codes: &[String]) -> String {
    let mut reported = codes
        .iter()
        .take(REPORTED_CODES)
        .map(|code| {
            code.chars()
                .filter(|character| !character.is_control())
                .take(REPORTED_CODE_CHARS)
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    if codes.len() > REPORTED_CODES {
        reported.push(format!("+{} more", codes.len() - REPORTED_CODES));
    }
    format!("{reported:?}")
}

#[cfg(rithmic_kit)]
fn decode_live_time(frame: &[u8]) -> Result<DecodedHistoryMessage, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    let message = rti::TimeBar::decode(frame).map_err(|_| ProtocolError::Decode)?;
    Ok(DecodedHistoryMessage::TimeBar {
        source: HistorySource::Live,
        bar: time_bar(
            BarFields {
                symbol: message.symbol,
                exchange: message.exchange,
                bar_type: message.r#type,
                prices: [
                    message.open_price,
                    message.high_price,
                    message.low_price,
                    message.close_price,
                ],
                trades: message.num_trades,
                volume: message.volume,
                bid_volume: message.bid_volume,
                ask_volume: message.ask_volume,
            },
            message.period,
            message.marker,
        )?,
    })
}

#[cfg(rithmic_kit)]
fn decode_tick_replay(frame: &[u8]) -> Result<DecodedHistoryMessage, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    let message = rti::ResponseTickBarReplay::decode(frame).map_err(|_| ProtocolError::Decode)?;
    let decoded = tick_replay_message(message);
    if let Err(error) = &decoded {
        report_unaccepted_tick_replay(frame, error);
    }
    decoded
}

#[cfg(rithmic_kit)]
fn tick_replay_message(
    message: crate::generated::rti::ResponseTickBarReplay,
) -> Result<DecodedHistoryMessage, ProtocolError> {
    validate_codes(
        &message.user_msg,
        &message.rq_handler_rp_code,
        &message.rp_code,
    )?;
    match code_shape(&message.rq_handler_rp_code, &message.rp_code)? {
        CodeShape::Terminal(accepted) => Ok(DecodedHistoryMessage::ReplayComplete {
            kind: ReplayKind::Tick,
            accepted,
        }),
        CodeShape::Data => Ok(DecodedHistoryMessage::TickBar {
            source: HistorySource::Replay,
            bar: tick_bar(
                BarFields {
                    symbol: message.symbol,
                    exchange: message.exchange,
                    bar_type: message.r#type,
                    prices: [
                        message.open_price,
                        message.high_price,
                        message.low_price,
                        message.close_price,
                    ],
                    trades: message.num_trades,
                    volume: message.volume,
                    bid_volume: message.bid_volume,
                    ask_volume: message.ask_volume,
                },
                message.sub_type,
                message.type_specifier,
                message.data_bar_seq_num,
                message.data_bar_ssboe,
                message.data_bar_usecs,
            )?,
        }),
    }
}

#[cfg(rithmic_kit)]
fn decode_live_tick(frame: &[u8]) -> Result<DecodedHistoryMessage, ProtocolError> {
    use crate::generated::rti;
    use prost::Message;

    let message = rti::TickBar::decode(frame).map_err(|_| ProtocolError::Decode)?;
    Ok(DecodedHistoryMessage::TickBar {
        source: HistorySource::Live,
        bar: tick_bar(
            BarFields {
                symbol: message.symbol,
                exchange: message.exchange,
                bar_type: message.r#type,
                prices: [
                    message.open_price,
                    message.high_price,
                    message.low_price,
                    message.close_price,
                ],
                trades: message.num_trades,
                volume: message.volume,
                bid_volume: message.bid_volume,
                ask_volume: message.ask_volume,
            },
            message.sub_type,
            message.type_specifier,
            message.data_bar_seq_num,
            message.data_bar_ssboe,
            message.data_bar_usecs,
        )?,
    })
}

#[cfg(rithmic_kit)]
struct BarFields {
    symbol: Option<String>,
    exchange: Option<String>,
    bar_type: Option<i32>,
    prices: [Option<f64>; 4],
    trades: Option<u64>,
    volume: Option<u64>,
    bid_volume: Option<u64>,
    ask_volume: Option<u64>,
}

#[cfg(rithmic_kit)]
fn time_bar(
    fields: BarFields,
    period: Option<String>,
    marker: Option<i32>,
) -> Result<DecodedTimeBar, ProtocolError> {
    let BarFields {
        symbol,
        exchange,
        bar_type,
        prices,
        trades,
        volume,
        bid_volume,
        ask_volume,
    } = fields;
    let bar_type = match bar_type {
        Some(1) => DecodedTimeBarType::Second,
        Some(2) => DecodedTimeBarType::Minute,
        Some(3) => DecodedTimeBarType::Daily,
        Some(4) => DecodedTimeBarType::Weekly,
        _ => return Err(ProtocolError::UnknownEnum("time_bar.type")),
    };
    let marker_seconds = marker.ok_or(ProtocolError::MissingField("time_bar.marker"))?;
    if marker_seconds < 0 {
        return Err(ProtocolError::InvalidNumber("time_bar.marker"));
    }
    Ok(DecodedTimeBar {
        identity: identity(symbol, exchange)?,
        bar_type,
        period: required_string("time_bar.period", period)?,
        marker_seconds,
        ohlc: ohlc(prices)?,
        trades,
        volume,
        bid_volume,
        ask_volume,
    })
}

#[cfg(rithmic_kit)]
fn tick_bar(
    fields: BarFields,
    sub_type: Option<i32>,
    type_specifier: Option<String>,
    sequences: Vec<String>,
    seconds: Vec<i32>,
    microseconds: Vec<i32>,
) -> Result<DecodedTickBar, ProtocolError> {
    let BarFields {
        symbol,
        exchange,
        bar_type,
        prices,
        trades,
        volume,
        bid_volume,
        ask_volume,
    } = fields;
    if bar_type != Some(1) || sub_type != Some(1) {
        return Err(ProtocolError::UnknownEnum("tick_bar.type"));
    }
    if sequences.is_empty()
        || sequences.len() > MAX_TICK_KEYS
        || sequences.len() != seconds.len()
        || sequences.len() != microseconds.len()
    {
        return Err(ProtocolError::ParallelFieldLength("tick_bar.keys"));
    }
    let keys = sequences
        .into_iter()
        .zip(seconds)
        .zip(microseconds)
        .map(|((sequence, seconds), microseconds)| {
            validate_string("tick_bar.sequence", &sequence)?;
            if seconds < 0 || !(0..1_000_000).contains(&microseconds) {
                return Err(ProtocolError::InvalidNumber("tick_bar.timestamp"));
            }
            Ok(TickBarKey {
                sequence,
                seconds,
                microseconds,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(DecodedTickBar {
        identity: identity(symbol, exchange)?,
        trades_per_bar: required_string("tick_bar.type_specifier", type_specifier)?,
        keys,
        ohlc: ohlc(prices)?,
        trades,
        volume,
        bid_volume,
        ask_volume,
    })
}

#[cfg(rithmic_kit)]
fn ohlc(prices: [Option<f64>; 4]) -> Result<Ohlc, ProtocolError> {
    let [Some(open), Some(high), Some(low), Some(close)] = prices else {
        return Err(ProtocolError::MissingField("bar.ohlc"));
    };
    if [open, high, low, close]
        .into_iter()
        .any(|value| !value.is_finite())
        || low > high
        || !(low..=high).contains(&open)
        || !(low..=high).contains(&close)
    {
        return Err(ProtocolError::InvalidNumber("bar.ohlc"));
    }
    Ok(Ohlc {
        open,
        high,
        low,
        close,
    })
}

#[cfg(rithmic_kit)]
enum CodeShape {
    Data,
    Terminal(bool),
}

#[cfg(rithmic_kit)]
fn code_shape(handler: &[String], terminal: &[String]) -> Result<CodeShape, ProtocolError> {
    match (handler.is_empty(), terminal.is_empty()) {
        (false, true) if accepted(handler) => Ok(CodeShape::Data),
        (false, true) => Err(ProtocolError::RejectedDataFrame),
        (true, false) => {
            let ok = replay_completed(terminal);
            if !ok {
                aeris_observability::diagnostic!(
                    "Aeris Rithmic history replay rejected: rp_code={terminal:?}"
                );
            }
            Ok(CodeShape::Terminal(ok))
        }
        _ => Err(ProtocolError::ResponseCodeShape),
    }
}

#[cfg(rithmic_kit)]
fn validate_codes(
    user_messages: &[String],
    handler: &[String],
    terminal: &[String],
) -> Result<(), ProtocolError> {
    if user_messages.len() > 2 {
        return Err(ProtocolError::RepeatedFieldLimitExceeded {
            field: "user_msg",
            maximum: 2,
        });
    }
    for value in user_messages {
        validate_string("user_msg", value)?;
    }
    validate_code_field("rq_handler_rp_code", handler)?;
    validate_code_field("rp_code", terminal)
}

#[cfg(rithmic_kit)]
fn validate_code_field(field: &'static str, codes: &[String]) -> Result<(), ProtocolError> {
    match codes {
        [] => Ok(()),
        [code] if code == "0" => Ok(()),
        [code, detail] if code.parse::<u32>().is_ok_and(|value| value > 0) => {
            validate_string(field, code)?;
            validate_string(field, detail)
        }
        _ => Err(ProtocolError::ResponseCodeShape),
    }
}

#[cfg(rithmic_kit)]
fn accepted(codes: &[String]) -> bool {
    codes.len() == 1 && codes[0] == "0"
}

/// Rithmic ends a replay over a window that holds no bars with code 7, "no
/// data": an empty answer, not a refusal. Any other code 7 is a refusal.
#[cfg(rithmic_kit)]
fn replay_completed(terminal: &[String]) -> bool {
    accepted(terminal) || matches!(terminal, [code, detail] if code == "7" && detail == "no data")
}

#[cfg(rithmic_kit)]
fn identity(
    symbol: Option<String>,
    exchange: Option<String>,
) -> Result<BarIdentity, ProtocolError> {
    Ok(BarIdentity {
        symbol: required_string("bar.symbol", symbol)?,
        exchange: required_string("bar.exchange", exchange)?,
    })
}

#[cfg(rithmic_kit)]
fn required_string(field: &'static str, value: Option<String>) -> Result<String, ProtocolError> {
    let value = value.ok_or(ProtocolError::MissingField(field))?;
    validate_string(field, &value)?;
    Ok(value)
}

#[cfg(rithmic_kit)]
fn validate_string(field: &'static str, value: &str) -> Result<(), ProtocolError> {
    if value.is_empty() {
        return Err(ProtocolError::EmptyField(field));
    }
    if value.len() > MAX_FIELD_BYTES {
        return Err(ProtocolError::FieldTooLong {
            field,
            maximum: MAX_FIELD_BYTES,
        });
    }
    if value.chars().any(char::is_control) {
        return Err(ProtocolError::ControlCharacter(field));
    }
    Ok(())
}

#[cfg(rithmic_kit)]
fn bound_frame(frame: &[u8]) -> Result<(), ProtocolError> {
    if frame.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            requested: frame.len(),
            maximum: MAX_FRAME_BYTES,
        });
    }
    Ok(())
}

#[cfg(all(test, rithmic_kit))]
mod tests {
    use super::*;
    use crate::{RithmicProtocolCodec, generated::rti};
    use prost::Message;

    #[test]
    fn decodes_live_bars() {
        let time = rti::TimeBar {
            template_id: 250,
            symbol: Some("ESM7".to_string()),
            exchange: Some("CME".to_string()),
            r#type: Some(rti::time_bar::BarType::MinuteBar.into()),
            period: Some("1".to_string()),
            marker: Some(1_800_000_000),
            num_trades: Some(10),
            volume: Some(20),
            bid_volume: Some(8),
            ask_volume: Some(12),
            open_price: Some(5_100.0),
            close_price: Some(5_101.0),
            high_price: Some(5_102.0),
            low_price: Some(5_099.0),
            settlement_price: None,
            has_settlement_price: None,
            must_clear_settlement_price: None,
        }
        .encode_to_vec();
        assert!(matches!(
            RithmicProtocolCodec::decode_history(&time).expect("time bar decodes"),
            DecodedHistoryMessage::TimeBar {
                source: HistorySource::Live,
                bar: DecodedTimeBar {
                    bar_type: DecodedTimeBarType::Minute,
                    marker_seconds: 1_800_000_000,
                    ..
                },
            }
        ));

        let tick = rti::TickBar {
            template_id: 251,
            symbol: Some("ESM7".to_string()),
            exchange: Some("CME".to_string()),
            r#type: Some(rti::tick_bar::BarType::TickBar.into()),
            sub_type: Some(rti::tick_bar::BarSubType::Regular.into()),
            type_specifier: Some("100".to_string()),
            data_bar_seq_num: vec!["opaque-1".to_string()],
            num_trades: Some(100),
            volume: Some(150),
            bid_volume: Some(70),
            ask_volume: Some(80),
            open_price: Some(5_100.0),
            close_price: Some(5_101.0),
            high_price: Some(5_102.0),
            low_price: Some(5_099.0),
            custom_session_open_ssm: None,
            data_bar_ssboe: vec![1_800_000_000],
            data_bar_usecs: vec![123_456],
        }
        .encode_to_vec();
        assert!(matches!(
            RithmicProtocolCodec::decode_history(&tick).expect("tick bar decodes"),
            DecodedHistoryMessage::TickBar {
                source: HistorySource::Live,
                bar: DecodedTickBar { keys, .. },
            }
                if keys[0].sequence == "opaque-1"
        ));
    }

    #[test]
    fn decodes_explicit_replay_completion() {
        let terminal = rti::ResponseTimeBarReplay {
            template_id: 203,
            rp_code: vec!["0".to_string()],
            ..Default::default()
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_history(&terminal).expect("terminal decodes"),
            DecodedHistoryMessage::ReplayComplete {
                kind: ReplayKind::Time,
                accepted: true,
            }
        );
    }

    #[test]
    fn invalid_ohlc_and_tick_key_shape_fail_closed() {
        let invalid = rti::TimeBar {
            template_id: 250,
            symbol: Some("ESM7".to_string()),
            exchange: Some("CME".to_string()),
            r#type: Some(rti::time_bar::BarType::MinuteBar.into()),
            period: Some("1".to_string()),
            marker: Some(1_800_000_000),
            open_price: Some(5_103.0),
            close_price: Some(5_101.0),
            high_price: Some(5_102.0),
            low_price: Some(5_099.0),
            ..Default::default()
        }
        .encode_to_vec();
        assert!(matches!(
            RithmicProtocolCodec::decode_history(&invalid),
            Err(ProtocolError::InvalidNumber("bar.ohlc"))
        ));

        let mismatched = rti::TickBar {
            template_id: 251,
            symbol: Some("ESM7".to_string()),
            exchange: Some("CME".to_string()),
            r#type: Some(rti::tick_bar::BarType::TickBar.into()),
            sub_type: Some(rti::tick_bar::BarSubType::Regular.into()),
            type_specifier: Some("100".to_string()),
            data_bar_seq_num: vec!["opaque-1".to_string()],
            data_bar_ssboe: vec![1_800_000_000],
            data_bar_usecs: Vec::new(),
            open_price: Some(5_100.0),
            close_price: Some(5_101.0),
            high_price: Some(5_102.0),
            low_price: Some(5_099.0),
            ..Default::default()
        }
        .encode_to_vec();
        assert!(matches!(
            RithmicProtocolCodec::decode_history(&mismatched),
            Err(ProtocolError::ParallelFieldLength("tick_bar.keys"))
        ));

        let malformed_rejection = rti::ResponseTimeBarReplay {
            template_id: 203,
            rp_code: vec!["1".to_string()],
            ..Default::default()
        }
        .encode_to_vec();
        assert!(matches!(
            RithmicProtocolCodec::decode_history(&malformed_rejection),
            Err(ProtocolError::ResponseCodeShape)
        ));

        let rejection = rti::ResponseTimeBarReplay {
            template_id: 203,
            rp_code: vec!["1".to_string(), "rejected".to_string()],
            ..Default::default()
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_history(&rejection).expect("rejection decodes"),
            DecodedHistoryMessage::ReplayComplete {
                kind: ReplayKind::Time,
                accepted: false,
            }
        );
    }

    #[test]
    fn unaccepted_reply_codes_are_bounded_and_printable() {
        assert_eq!(reported_codes(&[]), "[]");
        assert_eq!(
            reported_codes(&["3".to_string(), "bad\nrequest".to_string()]),
            r#"["3", "badrequest"]"#
        );
        let codes = (0..6).map(|code| code.to_string()).collect::<Vec<_>>();
        assert_eq!(reported_codes(&codes), r#"["0", "1", "2", "3", "+2 more"]"#);
        let long = "x".repeat(REPORTED_CODE_CHARS + 10);
        assert_eq!(
            reported_codes(&[long]),
            format!("{:?}", ["x".repeat(REPORTED_CODE_CHARS)])
        );
    }

    #[test]
    fn a_replay_over_an_empty_window_completes_while_other_code_seven_refuses() {
        let terminal = |detail: &str| {
            rti::ResponseTickBarReplay {
                template_id: 207,
                rp_code: vec!["7".to_string(), detail.to_string()],
                ..Default::default()
            }
            .encode_to_vec()
        };
        assert_eq!(
            RithmicProtocolCodec::decode_history(&terminal("no data"))
                .expect("empty replay decodes"),
            DecodedHistoryMessage::ReplayComplete {
                kind: ReplayKind::Tick,
                accepted: true,
            }
        );
        assert_eq!(
            RithmicProtocolCodec::decode_history(&terminal("permission denied"))
                .expect("refusal decodes"),
            DecodedHistoryMessage::ReplayComplete {
                kind: ReplayKind::Tick,
                accepted: false,
            }
        );
    }
}

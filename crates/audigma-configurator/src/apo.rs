//! Parser for Equalizer APO configuration text (AutoEQ `ParametricEQ.txt`, squig.link
//! `Filters.txt`) into an audigma EQ preset. The accepted subset and the conversion rules are
//! in `docs/processing/ParametricEq.md §9`. Everything here is pure: the caller reads the file
//! and passes its text.

use audigma_dsp::{EQ_MAX_FILTERS_PER_PRESET, EQ_Q_MAX, EqFilterType};
use audigma_settings::{EQ_SLOT_OFF, EqFilterConfig, EqPreset};
use schemars::JsonSchema;
use serde::Serialize;

/// A parsed APO file.
#[derive(Debug, Clone, PartialEq)]
pub struct ApoImport {
    /// `description` is `None`: the caller sets it (from [`suggested_description`] or the user).
    pub preset: EqPreset,
    /// Every `Preamp:` line, in file order (dropped: audigma's auto-preamp replaces it).
    pub preamps: Vec<ApoPreamp>,
    /// Things that were accepted but changed or skipped, in file order.
    pub notes: Vec<ApoLineNote>,
}

/// One `Preamp:` line.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct ApoPreamp {
    /// 1-based line number.
    pub line: usize,
    pub gain_db: f64,
    /// Position tokens in effect, `None` = all channels.
    pub channels: Option<Vec<String>>,
}

/// Something accepted but changed or skipped.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct ApoLineNote {
    /// 1-based line number.
    pub line: usize,
    pub message: String,
}

/// A line that cannot be imported.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct ApoLineError {
    /// 1-based line number.
    pub line: usize,
    pub message: String,
}

/// Parses APO config `text`. `positions` is the config's resolved `input.channel_positions`
/// (e.g. `["FL", "FR"]`). Collects every line error; `Err` when there is at least one.
///
/// The accepted subset and the conversion rules are described in
/// `docs/processing/ParametricEq.md §9`. Messages do not carry the line number; the caller
/// shows it next to the message.
pub fn parse(text: &str, positions: &[String]) -> Result<ApoImport, Vec<ApoLineError>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut filters = Vec::new();
    let mut preamps = Vec::new();
    let mut notes = Vec::new();
    let mut errors = Vec::new();
    let mut selection: Option<Vec<String>> = None;
    let mut on_count = 0usize;
    let mut over_limit_line = None;

    for (index, raw) in text.split('\n').enumerate() {
        let line = index + 1;
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((command, params)) = trimmed.split_once(':') else {
            errors.push(ApoLineError {
                line,
                message: "not an APO command (expected \"Command: parameters\")".to_string(),
            });
            continue;
        };
        let command = command.trim();
        let lower = command.to_ascii_lowercase();
        let mut fail = |message: String| errors.push(ApoLineError { line, message });
        if lower == "preamp" {
            match parse_preamp(params) {
                Ok(gain_db) => preamps.push(ApoPreamp {
                    line,
                    gain_db,
                    channels: selection.clone(),
                }),
                Err(message) => fail(message),
            }
        } else if lower == "channel" {
            match parse_channels(params, positions) {
                Ok(next) => selection = next,
                Err(message) => {
                    selection = None;
                    fail(message);
                }
            }
        } else if is_filter_command(&lower) {
            match parse_filter(params) {
                Ok(Parsed::Skipped(message)) => notes.push(ApoLineNote { line, message }),
                Ok(Parsed::Filter(mut filter, filter_notes)) => {
                    on_count += 1;
                    if on_count == EQ_MAX_FILTERS_PER_PRESET + 1 {
                        over_limit_line = Some(line);
                    }
                    notes.extend(
                        filter_notes
                            .into_iter()
                            .map(|message| ApoLineNote { line, message }),
                    );
                    filter.channels = selection.clone();
                    match filter.to_filter().validate() {
                        Ok(()) => filters.push(filter),
                        Err(problem) => fail(problem.to_string()),
                    }
                }
                Err(Rejected { message, counted }) => {
                    if counted {
                        on_count += 1;
                        if on_count == EQ_MAX_FILTERS_PER_PRESET + 1 {
                            over_limit_line = Some(line);
                        }
                    }
                    fail(message);
                }
            }
        } else {
            fail(format!(
                "\"{command}\" is not supported (only Preamp, Filter and Channel are)"
            ));
        }
    }

    if let Some(line) = over_limit_line {
        errors.push(ApoLineError {
            line,
            message: format!(
                "more than {EQ_MAX_FILTERS_PER_PRESET} filters ({on_count} in the file)"
            ),
        });
        errors.sort_by_key(|e| e.line);
    }
    if errors.is_empty() {
        Ok(ApoImport {
            preset: EqPreset {
                description: None,
                graphical: None,
                filters,
            },
            preamps,
            notes,
        })
    } else {
        Err(errors)
    }
}

/// `filter` optionally followed by a number (`Filter`, `Filter 1`, `Filter1`); lowercase input.
fn is_filter_command(lower: &str) -> bool {
    lower
        .strip_prefix("filter")
        .is_some_and(|rest| rest.trim().bytes().all(|b| b.is_ascii_digit()))
}

/// `Preamp: <x> dB`.
fn parse_preamp(params: &str) -> Result<f64, String> {
    let p = params.trim();
    let value = p
        .len()
        .checked_sub(2)
        .and_then(|cut| p.get(..cut).zip(p.get(cut..)))
        .filter(|(_, unit)| unit.eq_ignore_ascii_case("db"))
        .map(|(value, _)| value.trim());
    match value {
        Some(v) => parse_number(&v.replace(',', "."), "Preamp"),
        None => Err(format!("Preamp \"{p}\" is not a value in dB (e.g. -6 dB)")),
    }
}

/// Position token of an APO channel name.
fn apo_channel(name: &str) -> Option<&'static str> {
    Some(match name {
        "l" => "FL",
        "r" => "FR",
        "c" => "FC",
        "lfe" => "LFE",
        "rl" => "RL",
        "rr" => "RR",
        "rc" => "RC",
        "sl" => "SL",
        "sr" => "SR",
        _ => return None,
    })
}

/// `Channel: <names>` against the config's `positions`; `None` = every channel.
fn parse_channels(params: &str, positions: &[String]) -> Result<Option<Vec<String>>, String> {
    let names: Vec<&str> = params.split_whitespace().collect();
    if names.is_empty() {
        return Err("Channel needs at least one channel name".to_string());
    }
    if names.iter().any(|n| n.eq_ignore_ascii_case("all")) {
        return if names.len() == 1 {
            Ok(None)
        } else {
            Err("\"all\" cannot be combined with other channel names".to_string())
        };
    }
    let mut mapped = Vec::new();
    for name in names {
        if name.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!(
                "channel numbers are not supported, use names (\"{name}\")"
            ));
        }
        let token = apo_channel(&name.to_ascii_lowercase())
            .ok_or_else(|| format!("unknown channel name \"{name}\""))?;
        if !positions.iter().any(|p| p == token) {
            return Err(format!(
                "channel \"{name}\" ({token}) is not in the channel positions ({})",
                positions.join(", ")
            ));
        }
        mapped.push(token);
    }
    if positions.iter().all(|p| mapped.contains(&p.as_str())) {
        return Ok(None);
    }
    Ok(Some(
        positions
            .iter()
            .filter(|p| mapped.contains(&p.as_str()))
            .cloned()
            .collect(),
    ))
}

enum Parsed {
    /// OFF or `None`: nothing imported; the note says why.
    Skipped(String),
    /// A filter (channels not yet set) and the notes about it.
    Filter(EqFilterConfig, Vec<String>),
}

struct Rejected {
    message: String,
    /// The line was an ON filter (counts toward the filter limit).
    counted: bool,
}

/// Type spelling groups of APO's `BiQuadFilterFactory`.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Peaking,
    Modal,
    LowPass,
    HighPass,
    /// Shelf with Q at the given frequency (`LSC`/`HSC`).
    ShelfQ(EqFilterType),
    /// Shelf with a corner frequency (`LS`/`HS`).
    ShelfCorner(EqFilterType),
    Notch,
    AllPass,
}

impl Kind {
    fn filter_type(self) -> EqFilterType {
        match self {
            Self::Peaking | Self::Modal => EqFilterType::Peaking,
            Self::LowPass => EqFilterType::LowPass,
            Self::HighPass => EqFilterType::HighPass,
            Self::ShelfQ(t) | Self::ShelfCorner(t) => t,
            Self::Notch => EqFilterType::Notch,
            Self::AllPass => EqFilterType::AllPass,
        }
    }

    fn is_shelf(self) -> bool {
        matches!(self, Self::ShelfQ(_) | Self::ShelfCorner(_))
    }
}

/// `<ON|OFF> <type> [slope] Fc <f> Hz [Gain <g> dB] [Q <q> | BW Oct <n>]`, searched field by
/// field like Equalizer APO's own parser (`docs/processing/ParametricEq.md §9`).
fn parse_filter(params: &str) -> Result<Parsed, Rejected> {
    let params = params.replace(',', ".");
    let tokens: Vec<&str> = params.split_whitespace().collect();
    let reject = |message: String, counted: bool| Rejected { message, counted };
    let Some(state) = tokens.first() else {
        return Err(reject("filter has no parameters".to_string(), false));
    };
    if state.eq_ignore_ascii_case("off") {
        return Ok(Parsed::Skipped("filter is OFF, skipped".to_string()));
    }
    if !state.eq_ignore_ascii_case("on") {
        return Err(reject(
            format!("expected ON or OFF, found \"{state}\""),
            false,
        ));
    }
    let Some(type_name) = tokens.get(1) else {
        return Err(reject("filter has no type".to_string(), false));
    };
    let kind = match type_name.to_ascii_lowercase().as_str() {
        "none" => return Ok(Parsed::Skipped("filter type is None, skipped".to_string())),
        "pk" | "peq" => Kind::Peaking,
        "modal" => Kind::Modal,
        "lp" | "lpq" => Kind::LowPass,
        "hp" | "hpq" => Kind::HighPass,
        "ls" => Kind::ShelfCorner(EqFilterType::LowShelf),
        "lsc" => Kind::ShelfQ(EqFilterType::LowShelf),
        "hs" => Kind::ShelfCorner(EqFilterType::HighShelf),
        "hsc" => Kind::ShelfQ(EqFilterType::HighShelf),
        "no" => Kind::Notch,
        "ap" => Kind::AllPass,
        "bp" => {
            return Err(reject("band-pass (BP) is not supported".to_string(), true));
        }
        "iir" => {
            return Err(reject(
                "custom IIR coefficients are not supported".to_string(),
                true,
            ));
        }
        _ => {
            return Err(reject(format!("unknown filter type \"{type_name}\""), true));
        }
    };
    build_filter(kind, type_name, &tokens[2..]).map_err(|m| reject(m, true))
}

fn build_filter(kind: Kind, type_name: &str, tokens: &[&str]) -> Result<Parsed, String> {
    let mut i = 0;
    let mut notes = Vec::new();

    // Optional slope right after the type: `10.8 dB` or `6dB`.
    let mut slope = None;
    if let Some(first) = tokens.first() {
        let attached = strip_unit(first, "dB").filter(|v| parse_number(v, "").is_ok());
        if let Some(v) = attached {
            slope = Some(parse_number(v, "slope")?);
            i = 1;
        } else if parse_number(first, "").is_ok()
            && tokens.get(1).is_some_and(|u| u.eq_ignore_ascii_case("db"))
        {
            slope = Some(parse_number(first, "slope")?);
            i = 2;
        }
    }

    let (mut fc, mut gain, mut q, mut bw) = (None, None, None, None);
    while i < tokens.len() {
        let token = tokens[i];
        i += 1;
        let field = token.to_ascii_lowercase();
        let duplicate = |name: &str| format!("{name} is given twice");
        match field.as_str() {
            "fc" => {
                if fc.is_some() {
                    return Err(duplicate("Fc"));
                }
                let text = take_value(tokens, &mut i, Some("Hz"), "Fc")?;
                fc = Some(parse_freq(text)?);
            }
            "gain" => {
                if gain.is_some() {
                    return Err(duplicate("Gain"));
                }
                let text = take_value(tokens, &mut i, Some("dB"), "Gain")?;
                gain = Some(parse_number(text, "Gain")?);
            }
            "q" => {
                if q.is_some() {
                    return Err(duplicate("Q"));
                }
                let text = take_value(tokens, &mut i, None, "Q")?;
                q = Some(parse_number(text, "Q")?);
            }
            "bw" => {
                if bw.is_some() {
                    return Err(duplicate("BW"));
                }
                if !tokens.get(i).is_some_and(|t| t.eq_ignore_ascii_case("oct")) {
                    return Err("BW must be given as \"BW Oct <n>\"".to_string());
                }
                i += 1;
                let text = take_value(tokens, &mut i, None, "BW Oct")?;
                bw = Some(parse_number(text, "BW Oct")?);
            }
            "t60" if kind == Kind::Modal => {
                if !tokens
                    .get(i)
                    .is_some_and(|t| t.eq_ignore_ascii_case("target"))
                {
                    return Err("T60 must be given as \"T60 target <n> ms\"".to_string());
                }
                i += 1;
                let text = take_value(tokens, &mut i, Some("ms"), "T60 target")?;
                parse_number(text, "T60 target")?;
            }
            _ => return Err(format!("unexpected '{token}'")),
        }
    }

    let Some(fc) = fc else {
        return Err("no Fc (center or corner frequency)".to_string());
    };
    if q.is_some() && bw.is_some() {
        return Err("both Q and BW are given; use one".to_string());
    }
    if slope.is_some() && !kind.is_shelf() {
        return Err(format!(
            "slope is only meaningful for shelf filters, not {type_name}"
        ));
    }
    if slope.is_some() && q.is_some() {
        return Err("slope and Q are both given; use one".to_string());
    }
    if bw.is_some() && kind.is_shelf() {
        return Err(format!(
            "BW is not supported for shelf filters ({type_name})"
        ));
    }
    let filter_type = kind.filter_type();
    let bw_q = bw.map(bandwidth_to_q);
    let q = q.or(bw_q);

    let gain_db = if filter_type.has_gain() {
        Some(gain.ok_or_else(|| "no Gain".to_string())?)
    } else {
        if gain.is_some() {
            notes.push(format!("Gain ignored for {type_name}"));
        }
        None
    };

    let (freq_hz, q) = match kind {
        Kind::Peaking | Kind::Modal | Kind::AllPass => {
            (fc, Some(q.ok_or_else(|| "no Q".to_string())?))
        }
        Kind::LowPass | Kind::HighPass => (fc, q),
        Kind::Notch => match q {
            Some(q) => (fc, Some(q)),
            None => {
                notes.push("notch Q 30 (APO default) clamped to 20".to_string());
                (fc, Some(EQ_Q_MAX))
            }
        },
        Kind::ShelfQ(_) | Kind::ShelfCorner(_) => {
            let g = gain_db.unwrap_or(0.0);
            convert_shelf(kind, fc, g, slope, q)?
        }
    };

    Ok(Parsed::Filter(
        EqFilterConfig {
            filter_type,
            freq_hz,
            gain_db,
            q,
            channels: None,
        },
        notes,
    ))
}

/// `value` without a trailing `unit` (case-insensitive), when something is left.
fn strip_unit<'a>(token: &'a str, unit: &str) -> Option<&'a str> {
    let cut = token.len().checked_sub(unit.len()).filter(|c| *c > 0)?;
    let (value, tail) = (token.get(..cut)?, token.get(cut..)?);
    tail.eq_ignore_ascii_case(unit).then_some(value)
}

/// The value text at `tokens[*i]`, with its `unit` either attached (`100Hz`) or the next
/// token (`100 Hz`). Advances `*i` past what was consumed.
fn take_value<'a>(
    tokens: &[&'a str],
    i: &mut usize,
    unit: Option<&str>,
    what: &str,
) -> Result<&'a str, String> {
    let Some(&token) = tokens.get(*i) else {
        return Err(format!("{what} has no value"));
    };
    *i += 1;
    let Some(unit) = unit else {
        return Ok(token);
    };
    if let Some(value) = strip_unit(token, unit).filter(|v| parse_number(v, "").is_ok()) {
        return Ok(value);
    }
    if tokens.get(*i).is_some_and(|u| u.eq_ignore_ascii_case(unit)) {
        *i += 1;
        return Ok(token);
    }
    Err(format!("{what} \"{token}\" is not followed by {unit}"))
}

/// A finite `f64`; `what` names the field in the message.
fn parse_number(text: &str, what: &str) -> Result<f64, String> {
    match text.trim().parse::<f64>() {
        Ok(v) if v.is_finite() => Ok(v),
        _ => Err(format!("{what} \"{text}\" is not a number")),
    }
}

/// `Fc` with Equalizer APO's REW rule: a number text of at least 5 characters, without an
/// exponent, whose 4th character from the end is `.`, is thousands-grouped (`1.000` is 1000).
fn parse_freq(text: &str) -> Result<f64, String> {
    let value = parse_number(text, "Fc")?;
    let grouped = text.chars().count() >= 5
        && !text.contains(['e', 'E'])
        && text.chars().rev().nth(3) == Some('.');
    Ok(if grouped { value * 1000.0 } else { value })
}

/// Rounds to 6 significant digits, so converted values stay readable in the TOML.
fn round6(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let scale = 10f64.powi(5 - x.abs().log10().floor() as i32);
    (x * scale).round() / scale
}

/// `BW Oct n` to Q: `Q = 1 / (2 sinh(ln 2 / 2 * n))`, as in Equalizer APO.
fn bandwidth_to_q(octaves: f64) -> f64 {
    round6(1.0 / (2.0 * (std::f64::consts::LN_2 / 2.0 * octaves).sinh()))
}

/// Shelf Q from slope parameter `S` at gain `gain_db` (`A = 10^(g/40)`):
/// `Q = 1 / sqrt((A + 1/A)(1/S - 1) + 2)`.
fn shelf_q_from_slope(s: f64, gain_db: f64) -> Result<f64, String> {
    let a = 10f64.powf(gain_db / 40.0);
    let radicand = (a + 1.0 / a) * (1.0 / s - 1.0) + 2.0;
    if radicand.is_finite() && radicand > 0.0 {
        Ok(1.0 / radicand.sqrt())
    } else {
        Err(format!(
            "slope too steep for this gain (S {s}, gain {gain_db} dB)"
        ))
    }
}

/// Shelf frequency and Q, following Equalizer APO's `BiQuadFilterFactory`
/// (`docs/processing/ParametricEq.md §9`). `A = 10^(g/40)`.
///
/// - Slope `x` dB: `S = x / 12`; no slope and no Q: `S = 0.9`.
/// - `LSC`/`HSC`: the frequency is `fc` as written. A given Q is kept; otherwise
///   `Q = 1 / sqrt((A + 1/A)(1/S - 1) + 2)`.
/// - `LS`/`HS` (corner frequency, the DCX2496 convention): a given Q first becomes
///   `S = 1 / ((1/Q^2 - 2) / (A + 1/A) + 1)`; then `factor = 10^(|g| / (80 S))` and the
///   frequency is `fc * factor` for `LS`, `fc / factor` for `HS`. The Q is the given one, or
///   the Q from `S` as above.
///
/// Converted values are rounded to 6 significant digits; values copied from the file are
/// not.
fn convert_shelf(
    kind: Kind,
    fc: f64,
    gain_db: f64,
    slope: Option<f64>,
    q: Option<f64>,
) -> Result<(f64, Option<f64>), String> {
    let slope_s = slope.map_or(0.9, |x| x / 12.0);
    match kind {
        Kind::ShelfQ(_) => match q {
            Some(q) => Ok((fc, Some(q))),
            None => Ok((fc, Some(round6(shelf_q_from_slope(slope_s, gain_db)?)))),
        },
        Kind::ShelfCorner(t) => {
            let s = match q {
                Some(q) => {
                    let a = 10f64.powf(gain_db / 40.0);
                    let s = 1.0 / ((1.0 / (q * q) - 2.0) / (a + 1.0 / a) + 1.0);
                    if !(s.is_finite() && s > 0.0) {
                        return Err(format!(
                            "Q {q} gives no valid shelf slope at gain {gain_db} dB"
                        ));
                    }
                    s
                }
                None => slope_s,
            };
            let factor = 10f64.powf(gain_db.abs() / (80.0 * s));
            let freq = if t == EqFilterType::LowShelf {
                fc * factor
            } else {
                fc / factor
            };
            let q = match q {
                Some(q) => q,
                None => round6(shelf_q_from_slope(s, gain_db)?),
            };
            Ok((round6(freq), Some(q)))
        }
        _ => unreachable!("convert_shelf is called for shelves only"),
    }
}

/// The last path component (split on `/` and `\`) without its extension.
fn file_stem(file_name: &str) -> &str {
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    match base.rfind('.') {
        Some(dot) if dot > 0 => &base[..dot],
        _ => base,
    }
}

/// The file stem without a trailing `ParametricEQ` or `Filters` word (AutoEQ and squig.link
/// naming); empty when the stem is only that word. The word counts when it follows a space,
/// `_` or `-`, or in CamelCase names when it starts with an uppercase letter right after an
/// ASCII lowercase letter or digit (`HD650ParametricEQ`, but not `myfilters`).
fn stem_without_suffix_word(file_name: &str) -> &str {
    let stem = file_stem(file_name);
    for word in ["ParametricEQ", "Filters"] {
        let Some(cut) = stem.len().checked_sub(word.len()) else {
            continue;
        };
        let Some(tail) = stem.get(cut..) else {
            continue;
        };
        let head = &stem[..cut];
        let separated = head.is_empty() || head.ends_with([' ', '_', '-']);
        let camel_case = tail.starts_with(|c: char| c.is_ascii_uppercase())
            && head.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit());
        if tail.eq_ignore_ascii_case(word) && (separated || camel_case) {
            return head.trim().trim_end_matches(['_', '-']).trim();
        }
    }
    stem
}

/// Description suggested by a file name: the file stem without a trailing `ParametricEQ` or
/// `Filters` word (also in CamelCase names); the whole stem when nothing else is left.
pub fn suggested_description(file_name: &str) -> String {
    let stripped = stem_without_suffix_word(file_name);
    if stripped.is_empty() {
        file_stem(file_name).to_string()
    } else {
        stripped.to_string()
    }
}

/// Preset name suggested by a file name: the description lowercased, runs of characters
/// outside `a-z0-9` as `-`, at most 32 bytes; `preset` when nothing usable is left or the
/// result would be the reserved `off`.
pub fn suggested_name(file_name: &str) -> String {
    let mut name = String::new();
    for c in stem_without_suffix_word(file_name).chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            name.push(c);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    name.truncate(32);
    let name = name.trim_matches('-');
    if name.is_empty() || name == EQ_SLOT_OFF {
        "preset".to_string()
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audigma_dsp::EQ_DEFAULT_Q;
    use audigma_settings::is_valid_instance_name;

    const HD650: &str = include_str!("../tests/fixtures/apo/Sennheiser HD 650 ParametricEQ.txt");
    const MOONDROP: &str = include_str!("../tests/fixtures/apo/Moondrop Variations Filters.txt");
    const TWO_CHANNEL: &str = include_str!("../tests/fixtures/apo/Two Channel Filters.txt");

    fn pos(tokens: &[&str]) -> Vec<String> {
        tokens.iter().map(|t| t.to_string()).collect()
    }

    fn stereo() -> Vec<String> {
        pos(&["FL", "FR"])
    }

    fn ok(text: &str) -> ApoImport {
        parse(text, &stereo()).unwrap_or_else(|e| panic!("unexpected errors: {e:?}"))
    }

    fn errs(text: &str) -> Vec<ApoLineError> {
        parse(text, &stereo()).expect_err("expected errors")
    }

    /// The single filter of a one-line import.
    fn one(line: &str) -> EqFilterConfig {
        let import = ok(line);
        assert_eq!(import.preset.filters.len(), 1, "{import:?}");
        import.preset.filters[0].clone()
    }

    fn one_err(line: &str) -> ApoLineError {
        let mut e = errs(line);
        assert_eq!(e.len(), 1, "{e:?}");
        e.remove(0)
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() <= expected.abs() * 1e-4,
            "{actual} != {expected}"
        );
    }

    fn assert_filter(
        f: &EqFilterConfig,
        filter_type: EqFilterType,
        freq: f64,
        gain: Option<f64>,
        q: f64,
    ) {
        assert_eq!(f.filter_type, filter_type);
        assert_close(f.freq_hz, freq);
        match (f.gain_db, gain) {
            (Some(a), Some(b)) => assert_close(a, b),
            (a, b) => assert_eq!(a, b),
        }
        assert_close(f.q.unwrap_or(EQ_DEFAULT_Q), q);
    }

    // Source: https://github.com/jaakkopasanen/AutoEq
    // `results/oratory1990/over-ear/Sennheiser HD 650/`, MIT licence,
    // Copyright (c) 2018-2022 Jaakko Pasanen.
    #[test]
    fn hd650_autoeq_fixture() {
        let import = ok(HD650);
        let f = &import.preset.filters;
        assert_eq!(f.len(), 10);
        assert_eq!(import.preset.description, None);
        assert!(f.iter().all(|x| x.channels.is_none()));
        assert_eq!(f[0].filter_type, EqFilterType::LowShelf);
        assert_eq!(
            (f[0].freq_hz, f[0].gain_db, f[0].q),
            (105.0, Some(6.4), Some(0.70))
        );
        assert_eq!(f[1].filter_type, EqFilterType::Peaking);
        assert_eq!(
            (f[1].freq_hz, f[1].gain_db, f[1].q),
            (8800.0, Some(5.1), Some(1.42))
        );
        assert_eq!(f[5].filter_type, EqFilterType::HighShelf);
        assert_eq!(
            (f[5].freq_hz, f[5].gain_db, f[5].q),
            (10000.0, Some(-2.1), Some(0.70))
        );
        assert_eq!(
            (f[9].freq_hz, f[9].gain_db, f[9].q),
            (5332.0, Some(-1.1), Some(5.75))
        );
        assert_eq!(
            import.preamps,
            vec![ApoPreamp {
                line: 1,
                gain_db: -6.1,
                channels: None
            }]
        );
        assert!(import.notes.is_empty());
    }

    #[test]
    fn moondrop_squiglink_fixture_with_crlf() {
        let import = ok(MOONDROP);
        let f = &import.preset.filters;
        assert_eq!(f.len(), 10);
        assert!(f.iter().all(|x| x.filter_type == EqFilterType::Peaking));
        assert_eq!(
            (f[0].freq_hz, f[0].gain_db, f[0].q),
            (49.0, Some(0.6), Some(1.2))
        );
        assert_eq!(
            (f[9].freq_hz, f[9].gain_db, f[9].q),
            (14000.0, Some(-3.4), Some(1.0))
        );
        assert_eq!(import.preamps.len(), 1);
        assert_eq!(import.preamps[0].gain_db, -3.3);
        assert_eq!(import.preamps[0].line, 1);
    }

    #[test]
    fn two_channel_fixture_assigns_channels_and_preamps() {
        let import = ok(TWO_CHANNEL);
        let f = &import.preset.filters;
        assert_eq!(f.len(), 4);
        let fl = Some(pos(&["FL"]));
        let fr = Some(pos(&["FR"]));
        assert_eq!(f[0].channels, fl);
        assert_eq!(f[1].channels, fl);
        assert_eq!(f[2].channels, fr);
        assert_eq!(f[3].channels, fr);
        assert_eq!(f[1].filter_type, EqFilterType::LowShelf);
        assert_eq!(f[3].filter_type, EqFilterType::HighShelf);
        assert_eq!(
            import.preamps,
            vec![
                ApoPreamp {
                    line: 2,
                    gain_db: -3.3,
                    channels: fl
                },
                ApoPreamp {
                    line: 8,
                    gain_db: -2.8,
                    channels: fr
                },
            ]
        );
        assert_eq!(import.notes.len(), 1);
        assert_eq!(import.notes[0].line, 5);
        assert!(import.notes[0].message.contains("OFF"));
    }

    #[test]
    fn channel_selection_rules() {
        let line = "Channel: L R\nFilter: ON PK Fc 100 Hz Gain 1 dB Q 1";
        assert_eq!(ok(line).preset.filters[0].channels, None);

        let wide = pos(&["FL", "FR", "FC", "LFE"]);
        let r = parse(line, &wide).unwrap();
        assert_eq!(r.preset.filters[0].channels, Some(pos(&["FL", "FR"])));

        // positions order, deduplicated
        let r = parse(
            "Channel: lfe l L\nFilter: ON PK Fc 100 Hz Gain 1 dB Q 1",
            &wide,
        )
        .unwrap();
        assert_eq!(r.preset.filters[0].channels, Some(pos(&["FL", "LFE"])));

        // `all` resets
        let r = ok(
            "Channel: L\nFilter: ON PK Fc 100 Hz Gain 1 dB Q 1\nChannel: all\n\
             Filter: ON PK Fc 200 Hz Gain 1 dB Q 1",
        );
        assert_eq!(r.preset.filters[0].channels, Some(pos(&["FL"])));
        assert_eq!(r.preset.filters[1].channels, None);

        let e = one_err("Channel: SL");
        assert_eq!(e.line, 1);
        assert!(
            e.message.contains("FL") && e.message.contains("FR"),
            "{e:?}"
        );

        let e = one_err("Channel: 2");
        assert!(e.message.contains("channel numbers are not supported"));

        let e = one_err("Channel: X");
        assert!(e.message.contains('X'), "{e:?}");

        assert_eq!(one_err("Channel: all L").line, 1);
        assert_eq!(one_err("Channel:").line, 1);
    }

    #[test]
    fn bad_channel_line_keeps_parsing_following_filters() {
        let e = errs("Channel: X\nFilter: ON PK Fc 5 Hz Gain 1 dB Q 1");
        assert_eq!(e.iter().map(|e| e.line).collect::<Vec<_>>(), vec![1, 2]);
    }

    #[test]
    fn unsupported_commands_name_their_line() {
        for (i, cmd) in [
            "Include: other.txt",
            "GraphicEQ: 25 1; 40 2",
            "Convolution: ir.wav",
            "Copy: L=R",
            "Delay: 5 ms",
            "Device: Speakers",
            "If: x>1",
        ]
        .iter()
        .enumerate()
        {
            let text = format!("# c\n{}\n{cmd}", "\n".repeat(i));
            let e = one_err(&text);
            assert_eq!(e.line, 3 + i, "{cmd}");
            let name = cmd.split(':').next().unwrap();
            assert!(
                e.message.contains(&format!("\"{name}\" is not supported")),
                "{e:?}"
            );
        }
    }

    #[test]
    fn several_bad_lines_give_several_errors() {
        let e = errs("Include: a\nPreamp: -1 dB\nGraphicEQ: 1 2\nbogus line\n");
        assert_eq!(e.iter().map(|e| e.line).collect::<Vec<_>>(), vec![1, 3, 4]);
    }

    #[test]
    fn rejected_and_skipped_types() {
        let e = one_err("Filter: ON BP Fc 100 Hz Q 1");
        assert!(e.message.contains("band-pass (BP) is not supported"));
        let e = one_err("Filter: ON IIR Order 2 Coefficients 1 2 3");
        assert!(
            e.message
                .contains("custom IIR coefficients are not supported")
        );
        let e = one_err("Filter: ON XX Fc 100 Hz Gain 1 dB Q 1");
        assert!(e.message.contains("XX"));

        let r = ok("Filter: ON None");
        assert!(r.preset.filters.is_empty());
        assert_eq!(r.notes.len(), 1);
        assert_eq!(r.notes[0].line, 1);

        // OFF lines are skipped without validation
        let r = ok("\nFilter: OFF XX Fc 5 Hz");
        assert!(r.preset.filters.is_empty());
        assert_eq!(r.notes[0].line, 2);
        assert!(r.notes[0].message.contains("OFF"));
    }

    #[test]
    fn type_aliases_map_to_audigma_types() {
        let cases = [
            ("PK", EqFilterType::Peaking),
            ("PEQ", EqFilterType::Peaking),
            ("Modal", EqFilterType::Peaking),
            ("LSC", EqFilterType::LowShelf),
            ("HSC", EqFilterType::HighShelf),
            ("LP", EqFilterType::LowPass),
            ("LPQ", EqFilterType::LowPass),
            ("HP", EqFilterType::HighPass),
            ("HPQ", EqFilterType::HighPass),
            ("NO", EqFilterType::Notch),
            ("AP", EqFilterType::AllPass),
        ];
        for (name, expected) in cases {
            let f = one(&format!("Filter: ON {name} Fc 1000 Hz Gain 1 dB Q 2"));
            assert_eq!(f.filter_type, expected, "{name}");
        }
    }

    #[test]
    fn modal_accepts_t60_trailer_only() {
        let f = one("Filter: ON Modal Fc 100 Hz Gain 3 dB Q 5 T60 target 100 ms");
        assert_eq!(f.filter_type, EqFilterType::Peaking);
        let e = one_err("Filter: ON PK Fc 100 Hz Gain 3 dB Q 5 T60 target 100 ms");
        assert!(e.message.contains("T60"), "{e:?}");
    }

    #[test]
    fn defaults_and_dropped_gain() {
        for t in ["LP", "HP"] {
            let r = ok(&format!("Filter: ON {t} Fc 1000 Hz"));
            assert!(r.notes.is_empty());
            let f = &r.preset.filters[0];
            assert_eq!(f.gain_db, None);
            assert_eq!(f.q.unwrap_or(EQ_DEFAULT_Q), EQ_DEFAULT_Q);
        }

        let r = ok("Filter: ON NO Fc 1000 Hz");
        assert_eq!(r.preset.filters[0].q, Some(EQ_Q_MAX));
        assert_eq!(r.notes.len(), 1);
        assert!(r.notes[0].message.contains("clamped to 20"));

        let e = one_err("Filter: ON NO Fc 1000 Hz Q 25");
        assert!(e.message.contains("25"), "{e:?}");

        assert!(
            one_err("Filter: ON PK Fc 1000 Hz Gain 1 dB")
                .message
                .contains("no Q")
        );
        assert!(one_err("Filter: ON AP Fc 1000 Hz").message.contains("no Q"));

        let r = ok("Filter: ON LP Fc 8000 Hz Gain 3 dB");
        assert_eq!(r.preset.filters[0].gain_db, None);
        assert_eq!(r.notes.len(), 1);
        assert!(r.notes[0].message.contains("Gain ignored"));
    }

    #[test]
    fn shelf_conversions_match_hand_computed_values() {
        let cases: [(&str, EqFilterType, f64, f64, f64); 8] = [
            (
                "ON HS Fc 1000 Hz Gain -3.0 dB Q 0.7",
                EqFilterType::HighShelf,
                915.685,
                -3.0,
                0.7,
            ),
            (
                "ON LS Fc 300 Hz Gain 5.0 dB",
                EqFilterType::LowShelf,
                352.019,
                5.0,
                0.669426,
            ),
            (
                "ON HS Fc 1000 Hz Gain -3.0 dB",
                EqFilterType::HighShelf,
                908.518,
                -3.0,
                0.670320,
            ),
            (
                "ON LS 6dB Fc 50.0 Hz Gain 7.2 dB",
                EqFilterType::LowShelf,
                75.6781,
                7.2,
                0.489452,
            ),
            (
                "ON HS 12dB Fc 500 Hz Gain 5.0 dB",
                EqFilterType::HighShelf,
                432.982,
                5.0,
                std::f64::consts::FRAC_1_SQRT_2,
            ),
            (
                "ON LSC 10.8 dB Fc 300 Hz Gain 5.0 dB",
                EqFilterType::LowShelf,
                300.0,
                5.0,
                0.669426,
            ),
            (
                "ON LS Fc 300 Hz Gain 5.0 dB Q 0.6473",
                EqFilterType::LowShelf,
                355.812,
                5.0,
                0.6473,
            ),
            (
                "ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70",
                EqFilterType::LowShelf,
                105.0,
                6.4,
                0.70,
            ),
        ];
        for (line, t, freq, gain, q) in cases {
            let f = one(&format!("Filter: {line}"));
            assert_filter(&f, t, freq, Some(gain), q);
        }
        // copied 1:1, not rounded or recomputed
        let f = one("Filter: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70");
        assert_eq!((f.freq_hz, f.q), (105.0, Some(0.70)));
    }

    #[test]
    fn bandwidth_in_octaves_converts_to_q() {
        for (bw, q) in [
            ("1", std::f64::consts::SQRT_2),
            ("2", 0.666667),
            ("0.167", 8.63407),
        ] {
            let f = one(&format!("Filter: ON PEQ Fc 100 Hz Gain 1.0 dB BW Oct {bw}"));
            assert_close(f.q.unwrap(), q);
        }
    }

    #[test]
    fn decimal_comma_and_rew_thousands_rule() {
        let f = one("Filter: ON PK Fc 1000 Hz Gain -3,5 dB Q 1,41");
        assert_eq!(
            (f.freq_hz, f.gain_db, f.q),
            (1000.0, Some(-3.5), Some(1.41))
        );
        assert_eq!(
            one("Filter: ON PK Fc 1.000 Hz Gain 1 dB Q 1").freq_hz,
            1000.0
        );
        assert_eq!(
            one("Filter: ON PK Fc 1,000 Hz Gain 1 dB Q 1").freq_hz,
            1000.0
        );
        assert_eq!(
            one("Filter: ON PK Fc 10.000 Hz Gain 1 dB Q 1").freq_hz,
            10000.0
        );
        assert_eq!(
            one("Filter: ON PK Fc 100.5 Hz Gain 1 dB Q 1").freq_hz,
            100.5
        );
    }

    fn many(on: usize, off: usize) -> String {
        let mut s = String::new();
        for _ in 0..on {
            s.push_str("Filter: ON PK Fc 100 Hz Gain 1 dB Q 1\n");
        }
        for _ in 0..off {
            s.push_str("Filter: OFF PK Fc 100 Hz Gain 1 dB Q 1\n");
        }
        s
    }

    #[test]
    fn filter_count_limit() {
        assert_eq!(ok(&many(32, 0)).preset.filters.len(), 32);
        assert_eq!(ok(&many(32, 2)).preset.filters.len(), 32);
        let e = errs(&many(33, 0));
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].line, 33);
        assert!(
            e[0].message
                .contains("more than 32 filters (33 in the file)")
        );
        // OFF lines do not count toward N
        let e = errs(&many(34, 3));
        assert_eq!(e.len(), 1);
        assert!(e[0].message.contains("(34 in the file)"));
    }

    #[test]
    fn out_of_range_values_report_their_line() {
        let e = errs(
            "Filter: ON PK Fc 5 Hz Gain 1 dB Q 1\n\
             Filter: ON PK Fc 100 Hz Gain 25 dB Q 1\n\
             Filter: ON PK Fc 100 Hz Gain 1 dB Q 30",
        );
        assert_eq!(e.iter().map(|e| e.line).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert!(e[0].message.contains("freq_hz 5 is outside 10 to 20000"));
        assert!(e[1].message.contains("gain_db 25"));
        assert!(e[2].message.contains("q 30"));
    }

    #[test]
    fn malformed_lines() {
        assert!(
            one_err("Filter 1: ON PK Gain 1 dB Q 1")
                .message
                .contains("no Fc")
        );
        assert!(
            one_err("Filter: ON PK Fc 100 Hz Q 1")
                .message
                .contains("no Gain")
        );
        assert_eq!(one_err("Preamp: loud").line, 1);
        assert!(
            one_err("hello world")
                .message
                .contains("not an APO command")
        );
        let e = one_err("Filter: ON PK Fc 100 Hz Gain 1 dB Q 1 stray");
        assert!(e.message.contains("unexpected 'stray'"), "{e:?}");
        let e = one_err("Filter: ON PK Fc 100 Hz Gain 1 dB Q 1 BW Oct 1");
        assert!(e.message.contains('Q') && e.message.contains("BW"), "{e:?}");
        assert!(
            one_err("Filter: ON LS Fc 100 Hz Gain 1 dB BW Oct 1")
                .message
                .contains("BW")
        );
        assert!(
            one_err("Filter: ON PK 6dB Fc 100 Hz Gain 1 dB Q 1")
                .message
                .contains("slope")
        );
        let e = one_err("Filter: ON LSC 12 dB Fc 100 Hz Gain 1 dB Q 0.7");
        assert!(
            e.message.contains("slope") && e.message.contains('Q'),
            "{e:?}"
        );
    }

    #[test]
    fn preamp_forms() {
        let r = ok("Preamp: -6dB\nPreamp: 2,5 DB\nPreamp: -1.5 dB");
        let gains: Vec<f64> = r.preamps.iter().map(|p| p.gain_db).collect();
        assert_eq!(gains, vec![-6.0, 2.5, -1.5]);
        assert_eq!(one_err("Preamp: 3").line, 1);
        assert_eq!(one_err("Preamp: 3 Hz").line, 1);
    }

    #[test]
    fn bom_comments_blank_lines_and_command_forms() {
        let text = "\u{feff}# header\n\n   # indented comment\n\
                    Filter: ON PK Fc 100 Hz Gain 1 dB Q 1\r\n\
                    Filter1: ON PK Fc 200 Hz Gain 1 dB Q 1\n\
                    Filter  12: ON PK Fc 300 Hz Gain 1 dB Q 1\n\
                    filter: on pk fc 400 hz gain 1 db q 1\n";
        let r = ok(text);
        let freqs: Vec<f64> = r.preset.filters.iter().map(|f| f.freq_hz).collect();
        assert_eq!(freqs, vec![100.0, 200.0, 300.0, 400.0]);
        // error line numbers refer to the original text
        assert_eq!(one_err("\u{feff}# c\n\nbogus").line, 3);
    }

    #[test]
    fn too_steep_slope_is_an_error() {
        // S = 2.5, A = 10^(20/40): (A + 1/A)(1/S - 1) + 2 < 0
        let e = one_err("Filter: ON LSC 30 dB Fc 100 Hz Gain 20 dB");
        assert!(e.message.contains("slope too steep for this gain"), "{e:?}");
    }

    #[test]
    fn filename_helpers() {
        let cases = [
            (
                "Sennheiser HD 650 ParametricEQ.txt",
                "Sennheiser HD 650",
                "sennheiser-hd-650",
            ),
            (
                "Moondrop Variations Filters.txt",
                "Moondrop Variations",
                "moondrop-variations",
            ),
            ("path/to/My_File-ParametricEQ.txt", "My_File", "my-file"),
            ("C:\\eq\\HD800S Filters.txt", "HD800S", "hd800s"),
            ("noext", "noext", "noext"),
            ("ParametricEQ.txt", "ParametricEQ", "preset"),
            ("Off.txt", "Off", "preset"),
            (
                "MoondropVariationsFilters.txt",
                "MoondropVariations",
                "moondropvariations",
            ),
            ("HD650ParametricEQ.txt", "HD650", "hd650"),
            ("myfilters.txt", "myfilters", "myfilters"),
            (
                "MoondropVariationsfilters.txt",
                "MoondropVariationsfilters",
                "moondropvariationsfilters",
            ),
        ];
        for (file, description, name) in cases {
            assert_eq!(suggested_description(file), description, "{file}");
            assert_eq!(suggested_name(file), name, "{file}");
        }
        let long = format!("{}.txt", "abcdefghijklmnopqrstuvwxyz-abcdefghijklmn");
        let name = suggested_name(&long);
        assert_eq!(name, "abcdefghijklmnopqrstuvwxyz-abcde");
        let long = format!("{}-zzzz Filters.txt", "a".repeat(31));
        assert_eq!(suggested_name(&long), "a".repeat(31));
        for file in cases.map(|c| c.0).into_iter().chain([long.as_str()]) {
            let n = suggested_name(file);
            assert!(is_valid_instance_name(&n), "{n}");
            assert_ne!(n, EQ_SLOT_OFF);
        }
    }
}

//! Numbers as `ExpressionUtility.ParseNumber` reads them and as
//! `Double.ToString("G15", InvariantCulture)` writes them.

use std::num::FpCategory;

/// `ExpressionUtility.ParseNumber`: the text is trimmed; empty is 0; then
/// `Double.TryParse` with a leading sign, a decimal point and an exponent;
/// then `0x` hexadecimal and `0o` octal as a 32-bit integer; else `NaN`.
pub(crate) fn parse_number(text: &str) -> f64 {
    let text = text.trim();
    if text.is_empty() {
        return 0.0;
    }
    if let Some(value) = try_parse_double(text) {
        return value;
    }
    if let Some(digits) = text.strip_prefix("0x").filter(|d| is_all(d, 16)) {
        return int32(digits, 16);
    }
    if let Some(digits) = text.strip_prefix("0o").filter(|d| is_all(d, 8)) {
        return int32(digits, 8);
    }
    f64::NAN
}

fn is_all(digits: &str, radix: u32) -> bool {
    !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix))
}

/// `Int32.TryParse(AllowHexSpecifier)` and `Convert.ToInt32(text, 8)` take up
/// to 32 bits and keep the bit pattern, so `FFFFFFFF` is -1; more bits is
/// `NaN`.
fn int32(digits: &str, radix: u32) -> f64 {
    u32::from_str_radix(digits, radix).map_or(f64::NAN, |bits| {
        f64::from(i32::from_ne_bytes(bits.to_ne_bytes()))
    })
}

/// `Double.TryParse(text, AllowLeadingSign | AllowDecimalPoint |
/// AllowExponent, InvariantCulture)` in .NET 8 (`Number.Parsing.cs`
/// `TryParseFloat`): a decimal number, which may end in NUL characters, else
/// the symbols `Infinity`, `-Infinity` and `NaN` with an optional sign,
/// compared without case.
fn try_parse_double(text: &str) -> Option<f64> {
    let number = text.trim_end_matches('\0');
    if is_decimal(number.as_bytes()) {
        return number.parse().ok();
    }
    symbol(text)
}

fn symbol(text: &str) -> Option<f64> {
    let (sign, rest) = match text.as_bytes().first() {
        Some(b'+') => (1.0, &text[1..]),
        Some(b'-') => (-1.0, &text[1..]),
        _ => (1.0, text),
    };
    if rest.eq_ignore_ascii_case("Infinity") {
        Some(sign * f64::INFINITY)
    } else if rest.eq_ignore_ascii_case("NaN") {
        Some(f64::NAN)
    } else {
        None
    }
}

/// `[+|-] (digits [. digits*] | . digits) [(e|E) [+|-] digits]`. An exponent
/// mark without digits is not consumed, so it is left over and refused.
fn is_decimal(bytes: &[u8]) -> bool {
    let mut index = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let whole = digits(bytes, &mut index);
    let mut fraction = 0;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        fraction = digits(bytes, &mut index);
    }
    if whole + fraction == 0 {
        return false;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        let mut exponent = index + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        if digits(bytes, &mut exponent) > 0 {
            index = exponent;
        }
    }
    index == bytes.len()
}

fn digits(bytes: &[u8], index: &mut usize) -> usize {
    let start = *index;
    while bytes.get(*index).is_some_and(u8::is_ascii_digit) {
        *index += 1;
    }
    *index - start
}

/// `Double.ToString("G15", InvariantCulture)`: 15 significant digits rounded
/// half to even, trailing zeros removed; fixed notation when the exponent is
/// above -5 and below 15, else `d.dddE+XX` with at least two exponent digits.
pub(crate) fn format_number(value: f64) -> String {
    match value.classify() {
        FpCategory::Nan => return "NaN".to_owned(),
        FpCategory::Infinite if value.is_sign_negative() => return "-Infinity".to_owned(),
        FpCategory::Infinite => return "Infinity".to_owned(),
        FpCategory::Zero if value.is_sign_negative() => return "-0".to_owned(),
        FpCategory::Zero => return "0".to_owned(),
        FpCategory::Normal | FpCategory::Subnormal => {}
    }
    let scientific = format!("{:.14e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let all: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let significant = all.trim_end_matches('0');
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let body = if exponent > -5 && exponent < 15 {
        fixed(significant, exponent)
    } else {
        exponential(significant, exponent)
    };
    format!("{sign}{body}")
}

fn fixed(digits: &str, exponent: i32) -> String {
    let Ok(power) = usize::try_from(exponent) else {
        let zeros = usize::try_from(-exponent - 1).unwrap_or(0);
        return format!("0.{}{digits}", "0".repeat(zeros));
    };
    let whole = power + 1;
    if digits.len() <= whole {
        format!("{digits}{}", "0".repeat(whole - digits.len()))
    } else {
        format!("{}.{}", &digits[..whole], &digits[whole..])
    }
}

fn exponential(digits: &str, exponent: i32) -> String {
    let (first, rest) = digits.split_at(1);
    let point = if rest.is_empty() { "" } else { "." };
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{first}{point}{rest}E{sign}{:02}", exponent.unsigned_abs())
}

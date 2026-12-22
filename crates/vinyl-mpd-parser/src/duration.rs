/// Reads an XML duration such as `PT1H2M3.5S`, in seconds. Months and years, which have no fixed
/// length, count as 30 and 365 days.
pub fn parse_duration(text: &str) -> Option<f64> {
    let text = text.trim();
    let (sign, text) = text.strip_prefix('-').map_or((1.0, text), |rest| (-1.0, rest));
    let (date, time) = match text.strip_prefix('P')?.split_once('T') {
        Some((date, time)) => (date, time),
        None => (text.strip_prefix('P')?, ""),
    };
    const DAY: f64 = 86_400.0;
    let days = sum(date, &[('Y', 365.0 * DAY), ('M', 30.0 * DAY), ('W', 7.0 * DAY), ('D', DAY)])?;
    Some(sign * (days + sum(time, &[('H', 3600.0), ('M', 60.0), ('S', 1.0)])?))
}

fn sum(mut text: &str, units: &[(char, f64)]) -> Option<f64> {
    let mut total = 0.0;
    while !text.is_empty() {
        let end = text.find(|c: char| c.is_ascii_alphabetic())?;
        let unit = text[end..].chars().next()?;
        let (_, seconds) = units.iter().find(|(name, _)| *name == unit)?;
        total += text[..end].parse::<f64>().ok()? * seconds;
        text = &text[end + 1..];
    }
    Some(total)
}

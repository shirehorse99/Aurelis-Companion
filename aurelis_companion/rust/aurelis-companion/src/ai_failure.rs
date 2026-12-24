//! How the Companion reads an AI provider's failure: wait and retry, park the provider until a
//! human acts, or give up on the one request. Mirrors `AiChatClient` (402 and an exhausted 429
//! park the provider; `isAccountExhausted429`). Proven against `companion/vectors/ai-rules.json`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    /// Busy or timed out: ask again.
    Retry,
    /// Out of credit: stand the provider down for hours.
    Park,
    /// The key is refused (401/403): park until the key changes.
    AuthPark,
    /// The request itself is wrong; asking again will not help.
    Failed,
}

/// Same codes as `AiChatClient.EXHAUSTED_429_CODES` (Zhipu).
const EXHAUSTED_429_CODES: [&str; 2] = ["1113", "1304"];
/// Same phrases as `AiChatClient.EXHAUSTED_429_PHRASES`, matched case-insensitively.
/// Cohere's trial key says the same words for its minute as for its month; only the month parks.
const EXHAUSTED_429_PHRASES: [&str; 6] = ["credits are depleted", "insufficient balance", "quota exceeded", "billing", "daily free allocation", "api calls / month"];

/// Same list as `AiChatClient.PER_MINUTE_429`: a limit that resets within a minute is never a park,
/// whatever else the body says (Groq's TPM refusal links to its billing page).
const PER_MINUTE_429: [&str; 4] = ["per minute", "(tpm)", "(rpm)", "try again in"];

fn is_account_exhausted_429(body: &str) -> bool {
    let lower = body.to_lowercase();
    if PER_MINUTE_429.iter().any(|p| lower.contains(p)) {
        return false;
    }
    EXHAUSTED_429_CODES.iter().any(|c| body.contains(c)) || EXHAUSTED_429_PHRASES.iter().any(|p| lower.contains(p))
}

pub fn classify(http_code: Option<u16>, body: &str, timed_out: bool) -> FailureClass {
    if timed_out {
        return FailureClass::Retry;
    }
    match http_code {
        Some(402) => FailureClass::Park,
        Some(429) if is_account_exhausted_429(body) => FailureClass::Park,
        Some(429) | Some(408) => FailureClass::Retry,
        Some(c) if (500..600).contains(&c) => FailureClass::Retry,
        Some(401) | Some(403) => FailureClass::AuthPark,
        _ => FailureClass::Failed,
    }
}

/// How long a refusal itself says to wait: Groq's "Please try again in 14m24s", "in 4.5s", "in
/// 480ms". Groq's day is a rolling one: with its 100 requests used it lets one more through every
/// 14 min 24 s, and asking before that is refused every time.
pub fn stated_wait_ms(body: &str) -> Option<u64> {
    const SAYS: &str = "try again in ";
    let lower = body.to_lowercase();
    let mut rest = &lower[lower.find(SAYS)? + SAYS.len()..];
    let mut total = 0f64;
    let mut read = false;
    loop {
        let digits = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        let Ok(n) = rest[..digits].trim_end_matches('.').parse::<f64>() else { break };
        rest = &rest[digits..];
        let letters = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
        let unit = match &rest[..letters] {
            "ms" => 1.0,
            "s" => 1_000.0,
            "m" => 60_000.0,
            "h" => 3_600_000.0,
            "d" => 86_400_000.0,
            _ => break,
        };
        rest = &rest[letters..];
        total += n * unit;
        read = true;
    }
    (read && total.is_finite()).then(|| total.ceil() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_classes_match_vectors() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../companion/vectors/ai-rules.json");
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
        let v: serde_json::Value = serde_json::from_str(&text).expect("ai-rules.json is not JSON");
        let cases = v["failures"].as_array().expect("failure cases");
        assert!(cases.len() >= 15);
        for c in cases {
            let code = c["httpCode"].as_u64().map(|n| n as u16);
            let body = c["body"].as_str().unwrap();
            let want = match c["class"].as_str().unwrap() {
                "Retry" => FailureClass::Retry,
                "Park" => FailureClass::Park,
                "AuthPark" => FailureClass::AuthPark,
                "Failed" => FailureClass::Failed,
                other => panic!("unknown class {other}"),
            };
            assert_eq!(classify(code, body, c["timedOut"].as_bool().unwrap()), want, "case {c}");
            if let Some(wait) = c.get("statedWaitMs") {
                assert_eq!(stated_wait_ms(body), wait.as_u64(), "case {c}");
            }
        }
    }

    #[test]
    fn a_stated_wait_is_read_in_every_shape_it_comes() {
        for (body, want) in [
            ("Please try again in 14m24s. Need more tokens?", Some(864_000)),
            ("please TRY AGAIN IN 4.5s.", Some(4_500)),
            ("try again in 480ms", Some(480)),
            ("try again in 1h2m3s", Some(3_723_000)),
            ("try again in 2d", Some(172_800_000)),
            // Words, no figure: nothing is made up.
            ("Rate limit exceeded, try again shortly", None),
            ("try again in a few moments", None),
            ("try again in 5 minutes", None),
            ("try again in ", None),
            ("", None),
        ] {
            assert_eq!(stated_wait_ms(body), want, "{body}");
        }
    }
}

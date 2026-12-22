//! Extracts one-time passcodes (OTPs) from incoming SMS/MMS text messages.

#[derive(Debug, Clone)]
struct Candidate {
    code: String,
    start: usize,
    score: i32,
}

/// Returns the verification/OTP code contained in `body`, if any.
pub fn extract_otp(body: &str) -> Option<String> {
    if !has_otp_context(body) {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    let candidates = collect_candidates(body, &lower);
    candidates
        .into_iter()
        .filter(|candidate| candidate.score > 0)
        .max_by_key(|candidate| (candidate.score, std::cmp::Reverse(candidate.start)))
        .map(|candidate| candidate.code)
}

fn has_otp_context(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    const KEYWORDS: &[&str] = &[
        "otp",
        "one time password",
        "one-time password",
        "one time pass",
        "one-time pass",
        "one time code",
        "one-time code",
        "one time pin",
        "one-time pin",
        "verification code",
        "verify code",
        "security code",
        "login code",
        "auth code",
        "authentication code",
        "confirmation code",
        "activation code",
        "access code",
        "reset code",
        "passcode",
        "2fa",
        "mfa",
        "is your code",
        "your code is",
        "code is",
        "code:",
        "use code",
        "enter code",
        "pin is",
        "is your pin",
        "do not share",
        "don't share",
        "never share",
        "to verify",
        "to sign in",
        "to log in",
        "to login",
        "<#>",
    ];
    KEYWORDS.iter().any(|kw| has_phrase(&lower, kw)) || has_google_otp_prefix(body)
}

fn has_google_otp_prefix(body: &str) -> bool {
    let bytes = body.as_bytes();
    for (idx, win) in bytes.windows(3).enumerate() {
        if (win[0] == b'G' || win[0] == b'g')
            && win[1] == b'-'
            && win[2].is_ascii_digit()
            && (idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric())
        {
            return true;
        }
    }
    false
}

fn has_phrase(lower: &str, phrase: &str) -> bool {
    if phrase == "<#>" || phrase == "code:" {
        return lower.contains(phrase);
    }
    let bytes = lower.as_bytes();
    let pbytes = phrase.as_bytes();
    let mut from = 0;
    while let Some(rel) = lower[from..].find(phrase) {
        let start = from + rel;
        let end = start + pbytes.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

fn collect_candidates(body: &str, lower: &str) -> Vec<Candidate> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let mut end = i;
        let mut code = body[start..end].to_owned();

        // Handle 3-3 hyphenated codes like `512-904` when not part of a longer number/date.
        if code.len() == 3
            && end + 4 <= bytes.len()
            && bytes[end] == b'-'
            && bytes[end + 1..end + 4].iter().all(|b| b.is_ascii_digit())
            && (end + 4 == bytes.len() || !bytes[end + 4].is_ascii_digit())
        {
            let second = &body[end + 1..end + 4];
            end += 4;
            i = end;
            code.push_str(second);
        }

        if !(4..=8).contains(&code.len()) {
            continue;
        }
        if is_disqualified(body, lower, start, end) {
            continue;
        }
        let score = score_candidate(body, lower, start, end, code.len());
        out.push(Candidate { code, start, score });
    }
    out
}

fn is_disqualified(body: &str, lower: &str, start: usize, end: usize) -> bool {
    let bytes = body.as_bytes();
    // Skip digits glued to letters (except `G-123456` handled cleanly since `-` separates `G`),
    // or adjacent to `+`, `/`, or decimal dots/multi-segment dates.
    if start > 0 {
        let prev = bytes[start - 1];
        if prev.is_ascii_alphabetic() || matches!(prev, b'+' | b'/' | b'$' | b'*') {
            return true;
        }
        if prev == b'.' && start >= 2 && bytes[start - 2].is_ascii_digit() {
            return true;
        }
        if prev == b'-'
            && start >= 2
            && bytes[start - 2].is_ascii_digit()
        {
            return true;
        }
    }
    if end < bytes.len() {
        let next = bytes[end];
        if next.is_ascii_alphabetic() || matches!(next, b'/' | b'%') {
            return true;
        }
        if next == b'-' && end + 1 < bytes.len() && bytes[end + 1].is_ascii_digit() {
            return true;
        }
        if next == b'.' && end + 1 < bytes.len() && bytes[end + 1].is_ascii_digit() {
            return true;
        }
    }

    // Inside a URL token (e.g. `https://example.com/123456`).
    let token_start = body[..start]
        .rfind(char::is_whitespace)
        .map_or(0, |pos| pos + 1);
    let token_end = body[end..]
        .find(char::is_whitespace)
        .map_or(body.len(), |pos| end + pos);
    let token = &lower[token_start..token_end];
    if token.contains("://") || token.starts_with("www.") {
        return true;
    }

    // Currency, masked card/account, reference/order/helpline prefixes right before the number.
    let prefix = lower[..start].trim_end_matches([' ', ':', '-', '.']);
    const BAD_PREFIXES: &[&str] = &[
        "rs", "inr", "usd", "eur", "gbp", "xx", "xxx", "xxxx", "a/c", "ac", "acct", "card",
        "ending", "ending in", "no", "ref", "utr", "txn", "order", "id", "call", "dial",
        "helpline", "toll free", "₹", "€", "£",
    ];
    if BAD_PREFIXES.iter().any(|bad| {
        prefix.ends_with(bad)
            && prefix[..prefix.len() - bad.len()]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric())
    }) {
        return true;
    }

    // Duration / expiry numbers right after (e.g. `valid for 10 minutes`).
    let suffix = lower[end..].trim_start();
    const BAD_SUFFIXES: &[&str] = &[
        "min", "mins", "minute", "minutes", "sec", "secs", "second", "seconds", "hr", "hrs",
        "hour", "hours", "day", "days",
    ];
    BAD_SUFFIXES.iter().any(|bad| {
        suffix.starts_with(bad)
            && suffix[bad.len()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric())
    })
}

fn score_candidate(body: &str, lower: &str, start: usize, end: usize, len: usize) -> i32 {
    let mut score = match len {
        6 => 25,
        4 => 15,
        5 | 7 | 8 => 10,
        _ => 0,
    };

    let left_window_start = floor_char_boundary(lower, start.saturating_sub(36));
    let right_window_end = ceil_char_boundary(lower, (end + 40).min(lower.len()));
    let left = &lower[left_window_start..start];
    let right = &lower[end..right_window_end];

    const STRONG_LEFT: &[&str] = &[
        "otp is",
        "otp:",
        "otp -",
        "otp",
        "verification code is",
        "verification code:",
        "verification code",
        "code is",
        "code:",
        "code -",
        "passcode is",
        "passcode:",
        "passcode",
        "pin is",
        "pin:",
        "use code",
        "enter code",
        "use",
        "enter",
        "g-",
    ];
    if STRONG_LEFT.iter().any(|kw| {
        let trimmed = left.trim_end();
        trimmed.ends_with(kw) || left.contains(kw)
    }) {
        score += 100;
    }

    const STRONG_RIGHT: &[&str] = &[
        "is your otp",
        "is the otp",
        "is your one time",
        "is your one-time",
        "is your verification",
        "is your login",
        "is your security",
        "is your passcode",
        "is your code",
        "is the code",
        "is your pin",
        "to verify",
        "to sign in",
        "to log in",
        "to login",
    ];
    if STRONG_RIGHT.iter().any(|kw| right.trim_start().starts_with(kw)) {
        score += 110;
    }

    // Immediate punctuation-free Google-style `G-123456`.
    if start >= 2
        && &body.as_bytes()[start - 2..start] == b"G-"
        && (start == 2 || !body.as_bytes()[start - 3].is_ascii_alphanumeric())
    {
        score += 40;
    }

    score
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::extract_otp;

    #[test]
    fn extracts_bank_and_app_otps_while_ignoring_amounts_and_cards() {
        assert_eq!(
            extract_otp("123456 is your OTP for transaction of Rs.5000 on HDFC Bank Card XX1234. Do not share."),
            Some("123456".to_owned())
        );
        assert_eq!(
            extract_otp("492018 is your OTP for ₹5000 payment."),
            Some("492018".to_owned())
        );
        assert_eq!(
            extract_otp("Your IRCTC verification OTP is 849210, valid for 10 minutes."),
            Some("849210".to_owned())
        );
        assert_eq!(
            extract_otp("G-394812 is your Google verification code."),
            Some("394812".to_owned())
        );
        assert_eq!(
            extract_otp("Use 4821 as your login code for PhoneConnect"),
            Some("4821".to_owned())
        );
        assert_eq!(
            extract_otp("OTP: 739201 for Rs. 1500 purchase"),
            Some("739201".to_owned())
        );
        assert_eq!(
            extract_otp("Your WhatsApp code: 512-904\nTap here https://wa.me/123456"),
            Some("512904".to_owned())
        );
        assert_eq!(
            extract_otp("Your Swiggy OTP is 4920. Valid for 5 mins."),
            Some("4920".to_owned())
        );
    }

    #[test]
    fn ignores_non_otp_promos_transactions_and_phone_numbers() {
        assert_eq!(
            extract_otp("M&S End of Season Sale is LIVE: UP TO 50% OFF, Rs.750 voucher on Rs.5999 in-store. https://mm6.in/mnsind/QymDC5b1"),
            None
        );
        assert_eq!(
            extract_otp("Call me at +919876543210 or 1234 tomorrow."),
            None
        );
        assert_eq!(
            extract_otp("Debited Rs.2500 from A/c XX4821 on 16-12-2026 Ref 849201234"),
            None
        );
        assert_eq!(
            extract_otp("Your OTP expired. Request a new one from the app."),
            None
        );
    }
}

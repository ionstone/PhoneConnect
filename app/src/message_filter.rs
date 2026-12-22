//! Classifies incoming SMS/MMS messages when "Important notifications only" is enabled.

/// Returns `true` if an incoming message should raise a notification when the user
/// enables important-only message notifications (saved contacts, OTPs, banking,
/// deliveries, bookings, and urgent personal messages), while suppressing promotions.
pub fn is_important_message(
    address: &str,
    body: &str,
    is_saved_contact: bool,
    has_otp: bool,
) -> bool {
    if is_saved_contact || has_otp {
        return true;
    }
    if is_dlt_promotional_sender(address) {
        return false;
    }

    let lower = body.to_ascii_lowercase();
    let hard_urgent = has_hard_urgent_signal(&lower);
    let promo = looks_promotional(&lower);

    if is_commercial_sender(address) {
        if hard_urgent {
            return true;
        }
        if promo {
            return false;
        }
        return has_important_signal(&lower);
    }

    // Personal unsaved mobile/international number: notify unless it reads like promo spam.
    !promo || hard_urgent
}

fn is_dlt_promotional_sender(address: &str) -> bool {
    let trimmed = address.trim();
    let bytes = trimmed.as_bytes();
    // Indian TRAI DLT promotional headers follow `XX-SENDER-P`.
    bytes.len() >= 5
        && bytes[0].is_ascii_alphabetic()
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b'-'
        && (trimmed.ends_with("-P") || trimmed.ends_with("-p"))
}

fn is_commercial_sender(address: &str) -> bool {
    let trimmed = address.trim();
    if trimmed.bytes().any(|b| b.is_ascii_alphabetic()) {
        return true;
    }
    let digits = trimmed.bytes().filter(u8::is_ascii_digit).count();
    digits <= 8
}

fn has_hard_urgent_signal(lower: &str) -> bool {
    const HARD_PHRASES: &[&str] = &[
        "debited",
        "credited",
        "withdrawn",
        "out for delivery",
        "arriving today",
        "arriving soon",
        "suspicious",
        "unauthorized",
        "unauthorised",
        "fraud",
        "security alert",
        "password changed",
        "new login",
        "signed in",
        "payment due",
        "emi due",
        "bill due",
        "overdue",
        "pnr",
        "flight",
        "boarding",
        "appointment",
        "hospital",
        "lab report",
        "test report",
        "missed call",
        "voicemail",
        "urgent",
        "emergency",
    ];
    HARD_PHRASES.iter().any(|phrase| contains_term(lower, phrase))
}

fn has_important_signal(lower: &str) -> bool {
    const IMPORTANT_PHRASES: &[&str] = &[
        "txn",
        "transaction",
        "a/c",
        "acct",
        "upi",
        "neft",
        "imps",
        "rtgs",
        "spent rs",
        "spent inr",
        "spent $",
        "card ending",
        "balance is",
        "avl bal",
        "available bal",
        "dispatched",
        "shipped",
        "delivered",
        "tracking",
        "awb",
        "courier",
        "parcel",
        "your package",
        "order has been",
        "pickup pin",
        "cab",
        "driver",
        "reaching in",
        "delayed",
        "rescheduled",
        "cancelled",
        "canceled",
        "itinerary",
        "e-ticket",
        "ticket",
        "booking confirmed",
        "clinic",
        "prescription",
        "recharge failed",
        "plan expired",
        "validity expired",
        "kyc",
        "aadhaar",
        "passport",
        "visa",
        "declined",
        "bounced",
        "alert:",
    ];
    IMPORTANT_PHRASES
        .iter()
        .any(|phrase| contains_term(lower, phrase))
}

fn looks_promotional(lower: &str) -> bool {
    if lower.contains("% off") || lower.contains("%discount") || lower.contains("t&c apply") {
        return true;
    }
    const PROMO_PHRASES: &[&str] = &[
        "discount",
        "coupon",
        "promo code",
        "promocode",
        "voucher",
        "flash sale",
        "mega sale",
        "clearance sale",
        "sale ends",
        "big sale",
        "shop now",
        "buy now",
        "order now",
        "claim now",
        "grab now",
        "avail now",
        "book now",
        "apply now",
        "limited time offer",
        "exclusive offer",
        "special offer",
        "festive offer",
        "cashback",
        "pre-approved loan",
        "preapproved loan",
        "instant loan",
        "win rs",
        "won a prize",
        "gift voucher",
        "free gift",
        "reply stop",
        "opt out",
        "opt-out",
        "unsubscribe",
        "flat off",
        "off on your",
        "off on orders",
    ];
    PROMO_PHRASES
        .iter()
        .any(|phrase| contains_term(lower, phrase))
}

fn contains_term(lower: &str, term: &str) -> bool {
    if term.contains('/') || term.contains(':') || term.contains('&') || term.contains('$') {
        return lower.contains(term);
    }
    let bytes = lower.as_bytes();
    let tbytes = term.as_bytes();
    let mut from = 0;
    while let Some(rel) = lower[from..].find(term) {
        let start = from + rel;
        let end = start + tbytes.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::is_important_message;

    #[test]
    fn always_allows_saved_contacts_and_otps() {
        assert!(is_important_message(
            "+919876543210",
            "Hey, 50% off at Zara today!",
            true,
            false
        ));
        assert!(is_important_message(
            "JD-MYNTRA-P",
            "Use OTP 482910 to sign in",
            false,
            true
        ));
    }

    #[test]
    fn suppresses_promotions_and_dlt_p_headers() {
        assert!(!is_important_message(
            "JD-MYNTRA-P",
            "Big End of Season Sale! Your wardrobe refresh awaits.",
            false,
            false
        ));
        assert!(!is_important_message(
            "AD-SWIGGY",
            "Hungry? Use coupon SAVE50 for 50% discount on orders!",
            false,
            false
        ));
        assert!(!is_important_message(
            "57575",
            "Congratulations! Instant pre-approved loan up to 5 Lakhs. Apply now! T&C apply",
            false,
            false
        ));
        assert!(!is_important_message(
            "+919811112222",
            "MEGA SALE! 60% off on watches! Buy now or reply STOP to unsubscribe.",
            false,
            false
        ));
        assert!(!is_important_message(
            "VK-AIRTEL",
            "Explore exciting new movies and music in the Airtel app today.",
            false,
            false
        ));
    }

    #[test]
    fn allows_banking_deliveries_travel_and_unsaved_personal_texts() {
        assert!(is_important_message(
            "AD-HDFCBK-S",
            "Rs.1,250.00 debited from A/c **4321 via UPI. Avl Bal Rs.24,500",
            false,
            false
        ));
        assert!(is_important_message(
            "AX-AMAZON",
            "Out for delivery: Your package will arrive today by 7 PM.",
            false,
            false
        ));
        assert!(is_important_message(
            "VM-INDIGO",
            "Your flight 6E 214 PNR ABC123 is delayed by 30 mins.",
            false,
            false
        ));
        assert!(is_important_message(
            "+919876543210",
            "Hi, I am at the main gate with your parcel.",
            false,
            false
        ));
    }
}

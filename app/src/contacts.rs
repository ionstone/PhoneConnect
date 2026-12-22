//! Resolves caller names and photos from the last synced phonebook.

use std::collections::HashMap;
use std::sync::Arc;

use callaudio::PhoneContact;
use phonenumber::{Mode, PhoneNumber};

/// An ambiguous key maps to `None` so a number shared by contacts keeps its fallback label.
type NamesByNumber = HashMap<String, Option<ContactIdentity>>;

#[derive(Clone)]
struct ContactIdentity {
    name: Arc<str>,
    photo: Option<Arc<str>>,
}

impl ContactIdentity {
    fn view(&self) -> (&str, Option<&str>) {
        (&self.name, self.photo.as_deref())
    }
}

#[derive(Default)]
pub struct ContactNames {
    exact: NamesByNumber,
    local: NamesByNumber,
    national: NamesByNumber,
}

impl ContactNames {
    pub fn new(contacts: &[PhoneContact]) -> Self {
        let mut names = Self::default();
        for contact in contacts
            .iter()
            .filter(|contact| !contact.name.trim().is_empty())
        {
            let identity = ContactIdentity {
                name: Arc::from(contact.name.trim()),
                photo: contact.photo.as_deref().map(Arc::from),
            };
            for raw in &contact.numbers {
                let Some((digits, international)) = number_key(raw) else {
                    continue;
                };
                remember(&mut names.exact, digits.clone(), &identity);
                if !international {
                    remember(&mut names.local, digits.clone(), &identity);
                    if digits.len() >= 11 && !digits.starts_with('0') {
                        if let Some(number) = international_number(&digits) {
                            remember(&mut names.exact, calling_digits(&number), &identity);
                            for key in national_keys(&number) {
                                remember(&mut names.national, key, &identity);
                            }
                        }
                    }
                } else if let Some(number) = international_number(&digits) {
                    remember(&mut names.exact, calling_digits(&number), &identity);
                    for key in national_keys(&number) {
                        remember(&mut names.national, key, &identity);
                    }
                }
            }
        }
        names
    }

    pub fn display_identity(
        &self,
        number: Option<&str>,
        reported_name: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        if let Some((name, photo)) = number.and_then(|number| self.lookup(number)) {
            return (Some(name.to_owned()), photo.map(str::to_owned));
        }
        let fallback = reported_name.map(str::trim).filter(|name| !name.is_empty());
        (fallback.map(str::to_owned), None)
    }

    fn lookup(&self, raw: &str) -> Option<(&str, Option<&str>)> {
        if self.exact.is_empty() {
            return None;
        }
        let (digits, international) = number_key(raw)?;
        if let Some(name) = self.exact.get(&digits) {
            return name.as_ref().map(ContactIdentity::view);
        }
        if !international {
            if let Some(name) = self.national.get(&digits) {
                return name.as_ref().map(ContactIdentity::view);
            }
        }

        // Caller ID can omit the + even when it supplies the country code.
        let number = international_number(&digits)?;
        if let Some(name) = self.exact.get(&calling_digits(&number)) {
            return name.as_ref().map(ContactIdentity::view);
        }
        let [significant, domestic] = national_keys(&number);
        match (self.local.get(&significant), self.local.get(&domestic)) {
            (Some(left), Some(right)) => {
                let (name, photo) = left.as_ref()?.view();
                let (other_name, other_photo) = right.as_ref()?.view();
                (name == other_name).then_some((name, photo.filter(|_| photo == other_photo)))
            }
            (Some(name), _) | (_, Some(name)) => name.as_ref().map(ContactIdentity::view),
            _ => None,
        }
    }
}

fn remember(index: &mut NamesByNumber, number: String, identity: &ContactIdentity) {
    index
        .entry(number)
        .and_modify(|known| {
            let Some(existing) = known.as_mut() else {
                return;
            };
            if existing.name != identity.name {
                *known = None;
            } else if existing.photo.is_none() {
                existing.photo = identity.photo.clone();
            } else if identity.photo.is_some() && existing.photo != identity.photo {
                existing.photo = None;
            }
        })
        .or_insert_with(|| Some(identity.clone()));
}

fn number_key(raw: &str) -> Option<(String, bool)> {
    let raw = hfp::clean_number(raw);
    let address: String = raw
        .split([',', ';'])
        .next()?
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let dial = hfp::normalize_dial_string(&address).ok()?;
    let international = dial
        .strip_prefix('+')
        .or_else(|| dial.strip_prefix("00").filter(|rest| rest.len() >= 7));
    match international {
        Some(digits) => Some((digits.to_owned(), true)),
        None => Some((dial, false)),
    }
}

fn international_number(digits: &str) -> Option<PhoneNumber> {
    phonenumber::parse(None, format!("+{digits}"))
        .ok()
        .filter(PhoneNumber::is_valid)
}

fn calling_digits(number: &PhoneNumber) -> String {
    digits_only(&number.format().mode(Mode::E164).to_string())
}

fn national_keys(number: &PhoneNumber) -> [String; 2] {
    [
        number.national().to_string(),
        digits_only(&number.format().mode(Mode::National).to_string()),
    ]
}

fn digits_only(text: &str) -> String {
    text.chars().filter(char::is_ascii_digit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contact(name: &str, numbers: &[&str]) -> PhoneContact {
        PhoneContact {
            name: name.into(),
            numbers: numbers.iter().map(|number| (*number).to_owned()).collect(),
            emails: vec![],
            photo: None,
        }
    }

    #[test]
    fn matches_international_and_domestic_formats_in_both_directions() {
        let names = ContactNames::new(&[
            contact("Asha", &["+91 (98765) 43210", "(020) 7946 0123"]),
            contact("Ravi", &["98765 43211"]),
        ]);
        for dial in [
            "+919876543210",
            "00919876543210",
            "919876543210",
            "98765 43210",
            "+44 20 7946 0123",
        ] {
            assert_eq!(names.lookup(dial), Some(("Asha", None)), "{dial}");
        }
        assert_eq!(names.lookup("+919876543211"), Some(("Ravi", None)));
        assert_eq!(names.lookup("919876543211"), Some(("Ravi", None)));
    }

    #[test]
    fn uses_known_names_without_guessing_between_contacts() {
        let names = ContactNames::new(&[
            contact("Asha", &["+91 65025 30000", "+91 98765 43210"]),
            contact("Mira", &["+1 650 253 0000", "0091 98765 43210"]),
            contact("", &["555"]),
        ]);
        assert_eq!(names.lookup("+16502530000"), Some(("Mira", None)));
        assert_eq!(names.lookup("+916502530000"), Some(("Asha", None)));
        assert_eq!(names.lookup("6502530000"), None);
        assert_eq!(names.lookup("+919876543210"), None);
        assert_eq!(names.lookup("+44 6502530000"), None);
        assert_eq!(names.lookup("555"), None);
        assert_eq!(
            names
                .display_identity(Some("6502530000"), Some("Phone ID"))
                .0
                .as_deref(),
            Some("Phone ID")
        );
        assert_eq!(
            names
                .display_identity(Some("+16502530000"), Some("Phone ID"))
                .0
                .as_deref(),
            Some("Mira")
        );
        assert_eq!(names.display_identity(None, Some(" ")), (None, None));
    }

    #[test]
    fn resolves_photos_by_number_and_omits_conflicting_photos() {
        let mut asha = contact("Asha", &["+91 98765 43210", "+91 98765 43211"]);
        asha.photo = Some("photo-one".into());
        let mut other = contact("Asha", &["+91 98765 43211"]);
        other.photo = Some("photo-two".into());
        let names = ContactNames::new(&[asha, other]);
        assert_eq!(
            names.lookup("9876543210"),
            Some(("Asha", Some("photo-one")))
        );
        assert_eq!(names.lookup("9876543211"), Some(("Asha", None)));
    }

    #[test]
    fn keeps_photo_when_same_name_duplicate_lacks_photo_and_matches_country_without_plus() {
        let mut with_photo = contact("Neha", &["919876543212"]);
        with_photo.photo = Some("photo-neha".into());
        let without_photo = contact("Neha", &["+91 98765 43212"]);
        let names = ContactNames::new(&[with_photo, without_photo]);
        assert_eq!(names.lookup("9876543212"), Some(("Neha", Some("photo-neha"))));
        assert_eq!(
            names.lookup("+919876543212"),
            Some(("Neha", Some("photo-neha")))
        );
    }
}

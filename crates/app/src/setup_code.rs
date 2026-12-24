//! The setup code: who creates a new instance's first account proves that they run the server.
//! It comes from `SMARTFIRE_SETUP_CODE`, or is made anew each time the process starts, and the
//! server prints it then while no account exists.

use campfire_db::models::user::secure_compare;
use rand::seq::IndexedRandom;

/// Fewer characters than this in `SMARTFIRE_SETUP_CODE` could be guessed.
const MINIMUM_LENGTH: usize = 12;

/// Lowercase letters and digits, without those that look alike.
const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

#[derive(Debug, Clone)]
pub struct SetupCode {
    code: String,
    origin: Origin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Chosen,
    Generated,
    /// Generated, because the chosen one was too short.
    Replaced,
}

impl SetupCode {
    pub fn new(chosen: Option<&str>) -> Self {
        match chosen.map(normalize) {
            Some(code) if code.chars().count() >= MINIMUM_LENGTH => Self {
                code,
                origin: Origin::Chosen,
            },
            Some(_) => Self::generate(Origin::Replaced),
            None => Self::generate(Origin::Generated),
        }
    }

    fn generate(origin: Origin) -> Self {
        let mut rng = rand::rng();
        let code = (0..16)
            .map(|_| char::from(*ALPHABET.choose(&mut rng).expect("not empty")))
            .collect();
        Self { code, origin }
    }

    /// Capitals, spaces and dashes don't count. The time taken doesn't depend on where they differ.
    pub fn matches(&self, given: &str) -> bool {
        secure_compare(self.code.as_bytes(), normalize(given).as_bytes())
    }

    /// What the server prints at start while no account exists. A chosen code isn't repeated.
    pub fn announcement(&self) -> String {
        let code = self
            .code
            .as_bytes()
            .chunks(4)
            .map(String::from_utf8_lossy)
            .collect::<Vec<_>>()
            .join("-");
        match self.origin {
            Origin::Chosen => "No account exists yet. Create the first one in the browser with the setup code from SMARTFIRE_SETUP_CODE.".into(),
            Origin::Generated => format!(
                "No account exists yet. Create the first one in the browser with this setup code: {code}"
            ),
            Origin::Replaced => format!(
                "No account exists yet. SMARTFIRE_SETUP_CODE has fewer than {MINIMUM_LENGTH} characters and isn't used. Create the first account in the browser with this setup code: {code}"
            ),
        }
    }
}

fn normalize(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_code_is_used_and_not_repeated() {
        let code = SetupCode::new(Some("Correct-Horse Battery"));
        assert!(code.matches("correct-horse battery"));
        assert!(code.matches(" CORRECTHORSEBATTERY\n"));
        for wrong in ["", "correct", "correct horse batterz"] {
            assert!(!code.matches(wrong), "{wrong}");
        }
        assert!(!code.announcement().to_lowercase().contains("correct"));
    }

    #[test]
    fn a_generated_code_is_new_each_time_and_works_as_printed() {
        let code = SetupCode::new(None);
        let announcement = code.announcement();
        let printed = announcement.rsplit(' ').next().unwrap();
        assert_eq!(printed.len(), 19);
        assert!(code.matches(printed));
        assert!(!SetupCode::new(None).matches(printed));
        assert!(!code.matches(""));
    }

    #[test]
    fn a_short_code_is_replaced() {
        let code = SetupCode::new(Some("short - - - - -"));
        assert!(!code.matches("short"));
        let announcement = code.announcement();
        assert!(announcement.contains("fewer than 12 characters"));
        assert!(code.matches(announcement.rsplit(' ').next().unwrap()));
    }
}

//! The tablet status line. A message known in both languages is kept as a
//! pair, so that a language change shows it again in the new language.
//! Errors and notices exist in one language only: the first are left as
//! they are, the second are rebuilt by the next page in the new language.

#[derive(Debug, Default)]
pub(crate) struct StatusLine {
    pair: Option<(String, String)>,
}

impl StatusLine {
    /// Keeps a message known in both languages and returns the text to show.
    pub(crate) fn say(
        &mut self,
        french: bool,
        english: impl Into<String>,
        translation: impl Into<String>,
    ) -> String {
        let pair = (english.into(), translation.into());
        let text = if french { &pair.1 } else { &pair.0 }.clone();
        self.pair = Some(pair);
        text
    }

    /// Forgets the pair: the line now shows a text in one language only.
    pub(crate) fn show(&mut self) {
        self.pair = None;
    }

    /// The text to show after a language change, when the message is known
    /// in the new language.
    pub(crate) fn relabel(&self, french: bool) -> Option<&str> {
        self.pair
            .as_ref()
            .map(|(english, translation)| if french { translation } else { english }.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tablet_status_follows_the_language_of_known_messages_only() {
        let mut line = StatusLine::default();
        assert_eq!(line.relabel(false), None);
        let shown = line.say(true, "Conditions cleared.", "Conditions effacées.");
        assert_eq!(shown, "Conditions effacées.");
        assert_eq!(line.relabel(false), Some("Conditions cleared."));
        assert_eq!(line.relabel(true), Some("Conditions effacées."));
        // An error replaces it: a language change must not bring back the
        // older message over the error.
        line.show();
        assert_eq!(line.relabel(false), None);
        assert_eq!(
            line.say(false, "Report exported.", "Rapport exporté."),
            "Report exported."
        );
        assert_eq!(line.relabel(true), Some("Rapport exporté."));
    }
}

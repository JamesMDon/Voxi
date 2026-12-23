use crate::settings;
use crate::text::{self, FilterCategory, FilterOptions, Pronunciations};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const WORDS_FILE: &str = "words.txt";
const TEMPLATE: &str = "\
# Voxi pronunciations
# Add one written = spoken pair per line. Remove the # to try an example.
# Whole words & phrases ignore case. The last definition wins.
# Save to apply changes to the next reading with Pronunciation enabled.
#
# SQL = sequel
# Studio Ghibli = Studio Ghee-blee
";

pub(crate) struct Words {
    path: Option<PathBuf>,
    stamp: Option<(SystemTime, u64)>,
    rules: Option<Pronunciations>,
}

impl Default for Words {
    fn default() -> Self {
        Self {
            // A fresh install has no dictionary. Avoid probing AppData on
            // every hotkey until the user creates one via Edit pronunciations.
            path: settings::data_path(WORDS_FILE).filter(|p| p.try_exists().unwrap_or(true)),
            stamp: None,
            rules: None,
        }
    }
}

impl Words {
    pub(crate) fn ensure_file(&mut self) -> io::Result<PathBuf> {
        let path = settings::data_path(WORDS_FILE).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Windows did not provide an AppData directory",
            )
        })?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        create_template(&path)?;
        self.path = Some(path.clone());
        self.stamp = None;
        Ok(path)
    }

    pub(crate) fn read(&mut self, input: String, options: FilterOptions) -> String {
        if options.is_enabled(FilterCategory::Pronunciation) {
            self.refresh();
        }
        text::with_pronunciations(input, options, self.rules.as_ref())
    }

    fn refresh(&mut self) {
        let Some(path) = &self.path else { return };
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.stamp = None;
                self.rules = None;
                return;
            }
            Err(_) => return,
        };
        let stamp = metadata.modified().ok().map(|time| (time, metadata.len()));
        if stamp.is_some() && stamp == self.stamp {
            return;
        }
        // An editor may briefly lock the file. Keep the last good rules &
        // retry on the next reading unless both reading & compilation succeed.
        let Ok(contents) = fs::read_to_string(path) else {
            return;
        };
        let Ok(rules) = Pronunciations::parse(&contents) else {
            return;
        };
        self.rules = rules;
        self.stamp = stamp;
    }
}

fn create_template(path: &Path) -> io::Result<()> {
    match fs::File::create_new(path) {
        Ok(mut file) => file.write_all(TEMPLATE.as_bytes()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_file() => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_valid_phrase_wins_without_rewriting_custom_output() {
        let rules = Pronunciations::parse(
            "Studio = short\nStudio Ghibli = AFAIK $5\nGhibli = Ghibli\nC++ = C plus plus\nAFAIK = custom",
        )
        .unwrap();
        let input = "STUDIO Ghibli. Studio Ghiblis. Ghibli. C++ AFAIK. SEO.";
        assert_eq!(
            text::with_pronunciations(input.into(), FilterOptions::ALL, rules.as_ref()),
            "AFAIK $5. short Ghiblis. Ghibli. C plus plus custom. S-E-O."
        );
        assert_eq!(text::to_plain_text("Ghibli", FilterOptions::ALL), "Jiblee");
    }

    #[test]
    fn last_valid_definition_wins_and_output_stays_safe_for_speech() {
        assert!(Pronunciations::parse(TEMPLATE).unwrap().is_none());
        let rules = Pronunciations::parse(
            "\u{feff}  Café = old\r\nCAFÉ = ☕\0tea\ncafé = \n = empty\n# café = no\nbad line",
        )
        .unwrap();
        let read = |options| {
            text::with_pronunciations("Café caféine 中café".into(), options, rules.as_ref())
        };
        assert_eq!(read(FilterOptions::ALL), "☕ tea caféine 中café");
        assert_eq!(
            read(FilterOptions::ALL.toggled(FilterCategory::Pronunciation)),
            "Café caféine 中café"
        );
    }

    #[test]
    fn edits_reload_without_overwriting_existing_words_or_losing_them_on_read_failure() {
        let path = std::env::temp_dir().join(format!("voxi-{}-words.txt", std::process::id()));
        fs::File::create_new(&path).unwrap();
        fs::write(&path, "SQL = sequel").unwrap();
        create_template(&path).unwrap();
        let mut words = Words {
            path: Some(path.clone()),
            ..Words::default()
        };
        let mut read = || words.read("SQL".into(), FilterOptions::ALL);
        assert_eq!(read(), "sequel");
        fs::write(&path, [0xff]).unwrap();
        assert_eq!(read(), "sequel");
        fs::write(&path, "SQL = ess cue ell").unwrap();
        assert_eq!(read(), "ess cue ell");
        fs::remove_file(&path).unwrap();
        assert_eq!(read(), "SQL");
    }
}

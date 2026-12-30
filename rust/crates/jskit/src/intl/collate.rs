use std::cmp::Ordering;
use std::sync::LazyLock;

use icu_collator::options::CollatorOptions;
use icu_collator::preferences::{CollationCaseFirst, CollationNumericOrdering};
use icu_collator::{CollatorBorrowed, CollatorPreferences};
use icu_locale_core::Locale;

/// `new Intl.Collator(tag, { numeric })`. A tag JavaScript would reject falls back to the default order.
pub struct Collator(CollatorBorrowed<'static>);

impl Collator {
    pub fn new(tag: Option<&str>, numeric: bool) -> Self {
        let locale = tag.and_then(|tag| tag.parse::<Locale>().ok()).unwrap_or(Locale::UNKNOWN);
        let mut preferences = CollatorPreferences::from(&locale);
        preferences.case_first = Some(CollationCaseFirst::False);
        if numeric {
            preferences.numeric_ordering = Some(CollationNumericOrdering::True);
        }
        Collator(CollatorBorrowed::try_new(preferences, CollatorOptions::default()).expect("collation data is compiled in"))
    }

    pub fn compare(&self, left: &str, right: &str) -> Ordering {
        self.0.compare(left, right)
    }
}

/// `left.localeCompare(right)`.
pub fn compare(left: &str, right: &str) -> Ordering {
    static DEFAULT: LazyLock<Collator> = LazyLock::new(|| Collator::new(None, false));
    DEFAULT.compare(left, right)
}

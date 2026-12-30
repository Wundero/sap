//! Key-term evaluation conditions, metrics, and long-list policies.

use std::collections::BTreeMap;

use sap_domain::KeytermEntry;
use serde::{Deserialize, Serialize};

use crate::capture::SystemResult;
use crate::manifest::{Corpus, Item, KeytermKind, ReferenceKind, Split};
use crate::normalize::normalize;
use crate::runner::RunRecord;

/// Default number of entries in the long key-term condition.
pub const LONG_LIST_SIZE: usize = sap_domain::MAX_KEYTERMS;

/// Deterministic filler terms appended to reach the long-list limit.
pub const LONG_LIST_PADDING: &[&str] = &[
    "acetaminophen",
    "albuterol",
    "amlodipine",
    "amoxicillin",
    "atorvastatin",
    "azithromycin",
    "cetirizine",
    "citalopram",
    "clopidogrel",
    "cyclobenzaprine",
    "diazepam",
    "duloxetine",
    "escitalopram",
    "fluoxetine",
    "furosemide",
    "gabapentin",
    "hydrochlorothiazide",
    "ibuprofen",
    "insulin",
    "levothyroxine",
    "lisinopril",
    "losartan",
    "metoprolol",
    "montelukast",
    "naproxen",
    "omeprazole",
    "ondansetron",
    "pantoprazole",
    "paroxetine",
    "prednisone",
    "quetiapine",
    "sertraline",
    "simvastatin",
    "sotalol",
    "sumatriptan",
    "tamsulosin",
    "trazodone",
    "venlafaxine",
    "warfarin",
    "cognitive therapy",
    "behavioral activation",
    "exposure therapy",
    "family therapy",
    "group therapy",
    "occupational therapy",
    "physical therapy",
    "speech therapy",
    "trauma therapy",
    "acceptance therapy",
    "cbt",
    "dbt",
    "emdr",
    "act",
    "mi",
    "emotion regulation",
    "sleep hygiene",
    "stress management",
    "pain management",
    "case formulation",
    "safety planning",
    "grounding",
    "mindfulness",
    "relapse prevention",
    "crisis plan",
    "alex morgan",
    "casey rivera",
    "devon parker",
    "harper quinn",
    "jamie sutton",
    "jordan ellis",
    "kendall reese",
    "logan avery",
    "morgan blake",
    "parker williams",
    "quinn harper",
    "riley cameron",
    "sage taylor",
    "taylor morgan",
    "avery logan",
    "blake kendall",
    "cameron riley",
    "ellis jamie",
    "parker quinn",
    "reese jordan",
    "sutton harper",
    "taylor avery",
    "williams parker",
    "morgan rivera",
    "kendall sutton",
    "harper blake",
    "logan taylor",
    "quinn casey",
    "riley devon",
    "sage jordan",
    "avery cameron",
    "blake ellis",
    "casey parker",
    "devon harper",
    "ellis logan",
    "jamie quinn",
    "reese taylor",
    "rivera blake",
    "sutton casey",
    "taylor devon",
    "williams harper",
    "morgan logan",
    "kendall quinn",
    "harper reese",
    "logan sutton",
    "quinn williams",
    "riley avery",
    "sage blake",
    "cameron kendall",
    "ellis riley",
    "parker sage",
    "taylor quinn",
    "avery reese",
    "blake sutton",
    "casey taylor",
    "devon williams",
    "harper morgan",
    "jamie logan",
    "kendall rivera",
    "logan ellis",
    "morgan casey",
    "quinn devon",
    "riley harper",
    "sage jamie",
    "avery kendall",
    "blake logan",
    "cameron morgan",
    "ellis parker",
    "harper quinn",
    "jamie reese",
    "kendall sutton",
    "logan taylor",
    "morgan williams",
];

const fn default_long_list_size() -> usize {
    LONG_LIST_SIZE
}

/// Evaluation policy controlling alternate spellings and long-list size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KeytermEvaluationPolicy {
    /// Count alternate spellings as correct and send them in key-term hints.
    pub accept_alternate_spellings: bool,
    /// Number of entries in the long-list condition (1..=128).
    pub long_list_size: usize,
}

impl Default for KeytermEvaluationPolicy {
    fn default() -> Self {
        Self {
            accept_alternate_spellings: false,
            long_list_size: default_long_list_size(),
        }
    }
}

impl KeytermEvaluationPolicy {
    /// Returns whether this policy is the default.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Validates the long-list size against the shared keyterm limit.
    pub fn validate(&self) -> Result<(), String> {
        if self.long_list_size == 0 || self.long_list_size > sap_domain::MAX_KEYTERMS {
            return Err(format!(
                "keyterms.long_list_size must be between 1 and {}",
                sap_domain::MAX_KEYTERMS
            ));
        }
        Ok(())
    }
}

/// One of the three key-term hint conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeytermCondition {
    /// No key-term hints.
    None,
    /// Only the item's own terms.
    Own,
    /// Item terms plus filler terms near the 128-entry limit.
    Long,
}

impl KeytermCondition {
    /// Stable lower-case name used in reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Own => "own",
            Self::Long => "long",
        }
    }
}

/// Measures for one key-term condition in one system and language.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KeytermMetrics {
    /// Clips with a usable result in this condition.
    pub items: usize,
    /// Expected key-term clips missing or failed in this condition.
    pub missing_items: usize,
    /// Spoken terms expected across term clips.
    pub spoken_terms: usize,
    /// Spoken terms written correctly.
    pub terms_found: usize,
    /// `terms_found / spoken_terms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terms_found_share: Option<f64>,
    /// Terms written though not spoken in the clip.
    pub added_terms: usize,
    /// Clips with at least one wrongly added term.
    pub clips_with_added_terms: usize,
    /// `clips_with_added_terms / items`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_clip_share: Option<f64>,
    /// Word errors outside expected and hinted key terms.
    pub other_word_errors: u64,
    /// Non-key-term reference words.
    pub other_ref_words: u64,
    /// `other_word_errors / other_ref_words`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_wer: Option<f64>,
}

/// Extra latency caused by the long key-term list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeytermSpeed {
    /// Clips with both none and long latencies.
    pub items: usize,
    /// Mean latency without terms in milliseconds.
    pub none_mean_latency_ms: f64,
    /// Mean latency with the long list in milliseconds.
    pub long_mean_latency_ms: f64,
    /// `long - none` mean latency in milliseconds.
    pub extra_mean_latency_ms: f64,
    /// `long / none` ratio when the none latency is positive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
}

/// Key-term report for one system and language.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeytermLanguageReport {
    /// Model label or `consensus`.
    pub system: String,
    /// Reference language tag.
    pub language: String,
    /// Term-containing clips scored.
    pub term_items: usize,
    /// Distractor clips scored.
    pub distractor_items: usize,
    /// Measures without hints.
    pub none: KeytermMetrics,
    /// Measures with only the item's own terms.
    pub own: KeytermMetrics,
    /// Measures with the long list.
    pub long: KeytermMetrics,
    /// Extra latency with the long list, when timed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<KeytermSpeed>,
}

/// Aggregate added-term counts used by the evaluation gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeytermAddedSummary {
    /// Expected key-term clips in the selected split.
    pub expected_items: usize,
    /// Clips scored with a usable result in the condition.
    pub items: usize,
    /// Expected clips missing or failed in this condition.
    pub missing_items: usize,
    /// Terms added wrongly across clips.
    pub added_terms: usize,
    /// Clips with at least one wrongly added term.
    pub clips_with_added_terms: usize,
    /// `clips_with_added_terms / items`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_clip_share: Option<f64>,
}

/// One item's key-term measurements for one condition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeytermItemMetrics {
    /// Spoken terms expected for this clip.
    pub spoken_terms: usize,
    /// Spoken terms correctly written.
    pub terms_found: usize,
    /// Terms written though not spoken.
    pub added_terms: usize,
    /// Non-key-term word errors.
    pub other_word_errors: u64,
    /// Non-key-term reference words.
    pub other_ref_words: u64,
}

/// Builds the key-term hint entries for one item and condition.
#[must_use]
pub fn keyterm_entries(
    item: &Item,
    condition: KeytermCondition,
    corpus: &Corpus,
    policy: &KeytermEvaluationPolicy,
) -> Option<Vec<KeytermEntry>> {
    let metadata = item.keyterms.as_ref()?;
    match condition {
        KeytermCondition::None => None,
        KeytermCondition::Own => Some(
            metadata
                .terms
                .iter()
                .map(|term| entry(term, policy))
                .collect(),
        ),
        KeytermCondition::Long => {
            let size = policy.long_list_size.clamp(1, sap_domain::MAX_KEYTERMS);
            let mut entries = Vec::with_capacity(size);
            let mut seen = std::collections::BTreeSet::new();
            let mut total_chars = 0_usize;
            let mut terms: Vec<crate::manifest::KeytermTerm> = metadata.terms.to_vec();
            for other in &corpus.items {
                if let Some(other_metadata) = &other.keyterms {
                    terms.extend(other_metadata.terms.iter().cloned());
                }
            }
            for filler in LONG_LIST_PADDING {
                terms.push(crate::manifest::KeytermTerm {
                    term: (*filler).to_owned(),
                    alternates: Vec::new(),
                });
            }
            for term in &terms {
                if entries.len() >= size {
                    break;
                }
                let key = term.term.trim().to_ascii_lowercase();
                if key.is_empty() || !seen.insert(key) {
                    continue;
                }
                let chars = accepted_spellings(term, policy)
                    .iter()
                    .map(|spelling| spelling.chars().count())
                    .sum::<usize>();
                if total_chars + chars > sap_domain::MAX_KEYTERMS_TOTAL_CHARS {
                    break;
                }
                total_chars += chars;
                entries.push(entry(term, policy));
            }
            Some(entries)
        }
    }
}

fn entry(term: &crate::manifest::KeytermTerm, policy: &KeytermEvaluationPolicy) -> KeytermEntry {
    if policy.accept_alternate_spellings && !term.alternates.is_empty() {
        let mut keys = vec![term.term.clone()];
        keys.extend(term.alternates.iter().cloned());
        KeytermEntry::Group { keys }
    } else {
        KeytermEntry::Plain(term.term.clone())
    }
}

/// Computes key-term metrics for one item and condition.
#[must_use]
pub fn keyterm_item_metrics(
    item: &Item,
    result: &SystemResult,
    corpus: &Corpus,
    policy: &KeytermEvaluationPolicy,
    _condition: KeytermCondition,
    language: &str,
) -> Option<KeytermItemMetrics> {
    let metadata = item.keyterms.as_ref()?;
    if !result.is_usable() {
        return None;
    }
    let hypothesis = normalize(result.transcript.as_deref().unwrap_or_default(), language);
    let reference = normalize(
        &item
            .reference
            .segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        language,
    );
    let mut spoken_terms = 0_usize;
    let mut terms_found = 0_usize;
    if metadata.kind == KeytermKind::Term {
        for term in &metadata.terms {
            spoken_terms += 1;
            let found = accepted_spellings(term, policy)
                .iter()
                .any(|spelling| contains_sequence(&hypothesis, &normalize(spelling, language)));
            if found {
                terms_found += 1;
            }
        }
    }
    let expected_keys: std::collections::BTreeSet<String> = if metadata.kind == KeytermKind::Term {
        metadata
            .terms
            .iter()
            .map(|term| term.term.trim().to_lowercase())
            .collect()
    } else {
        std::collections::BTreeSet::new()
    };
    let own_metadata_patterns: std::collections::BTreeSet<Vec<String>> =
        if metadata.kind == KeytermKind::Term {
            metadata
                .terms
                .iter()
                .flat_map(|term| {
                    std::iter::once(term.term.clone()).chain(term.alternates.iter().cloned())
                })
                .map(|spelling| normalize(&spelling, language))
                .filter(|tokens| !tokens.is_empty())
                .collect()
        } else {
            std::collections::BTreeSet::new()
        };
    let candidates = candidate_terms(corpus);
    let mut added_terms = 0_usize;
    for (key, term) in &candidates {
        if expected_keys.contains(&key.to_lowercase()) {
            continue;
        }
        for spelling in accepted_spellings(term, policy) {
            let pattern = normalize(&spelling, language);
            if pattern.is_empty()
                || own_metadata_patterns.contains(&pattern)
                || contains_sequence(&reference, &pattern)
            {
                continue;
            }
            added_terms += count_sequence(&hypothesis, &pattern);
        }
    }
    let ref_patterns: Vec<Vec<String>> = if metadata.kind == KeytermKind::Term {
        metadata
            .terms
            .iter()
            .flat_map(|term| {
                accepted_spellings(term, policy)
                    .into_iter()
                    .map(|spelling| normalize(&spelling, language))
                    .filter(|tokens| !tokens.is_empty())
                    .collect::<Vec<_>>()
            })
            .collect()
    } else {
        Vec::new()
    };
    let ref_mask = token_mask(&reference, &ref_patterns);
    let hyp_patterns: Vec<Vec<String>> = candidates
        .values()
        .flat_map(|term| accepted_spellings(term, policy))
        .map(|spelling| normalize(&spelling, language))
        .filter(|tokens| !tokens.is_empty())
        .collect();
    let hyp_mask = token_mask(&hypothesis, &hyp_patterns);
    let other_word_errors = balanced_edit(&reference, &hypothesis, &ref_mask, &hyp_mask);
    let other_ref_words = ref_mask.iter().filter(|masked| !**masked).count() as u64;
    Some(KeytermItemMetrics {
        spoken_terms,
        terms_found,
        added_terms,
        other_word_errors,
        other_ref_words,
    })
}

fn candidate_terms(
    corpus: &Corpus,
) -> std::collections::BTreeMap<String, crate::manifest::KeytermTerm> {
    let mut terms = std::collections::BTreeMap::new();
    for item in &corpus.items {
        if let Some(metadata) = &item.keyterms {
            for term in &metadata.terms {
                let key = term.term.trim().to_ascii_lowercase();
                if !key.is_empty() {
                    terms.entry(key).or_insert_with(|| term.clone());
                }
            }
        }
    }
    for filler in LONG_LIST_PADDING {
        let key = filler.trim().to_ascii_lowercase();
        terms
            .entry(key)
            .or_insert_with(|| crate::manifest::KeytermTerm {
                term: (*filler).to_owned(),
                alternates: Vec::new(),
            });
    }
    terms
}

fn accepted_spellings(
    term: &crate::manifest::KeytermTerm,
    policy: &KeytermEvaluationPolicy,
) -> Vec<String> {
    let mut spellings = vec![term.term.clone()];
    if policy.accept_alternate_spellings {
        spellings.extend(term.alternates.iter().cloned());
    }
    spellings
}

fn contains_sequence(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn count_sequence(haystack: &[String], needle: &[String]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    let mut count = 0;
    let mut index = 0;
    while index + needle.len() <= haystack.len() {
        if &haystack[index..index + needle.len()] == needle {
            count += 1;
            index += needle.len();
        } else {
            index += 1;
        }
    }
    count
}

fn token_mask(tokens: &[String], patterns: &[Vec<String>]) -> Vec<bool> {
    let mut mask = vec![false; tokens.len()];
    for pattern in patterns {
        if pattern.is_empty() || tokens.len() < pattern.len() {
            continue;
        }
        for start in 0..=tokens.len() - pattern.len() {
            if &tokens[start..start + pattern.len()] == pattern.as_slice() {
                for flag in &mut mask[start..start + pattern.len()] {
                    *flag = true;
                }
            }
        }
    }
    mask
}

fn balanced_edit(
    reference: &[String],
    hypothesis: &[String],
    ref_mask: &[bool],
    hyp_mask: &[bool],
) -> u64 {
    let rows = reference.len() + 1;
    let columns = hypothesis.len() + 1;
    let mut cost = vec![u32::MAX; rows * columns];
    let mut other = vec![u32::MAX; rows * columns];
    cost[0] = 0;
    other[0] = 0;
    let relax = |cost: &mut [u32],
                 other: &mut [u32],
                 index: usize,
                 next: usize,
                 add_cost: u32,
                 add_other: u32| {
        let candidate = (cost[index] + add_cost, other[index] + add_other);
        if candidate.0 < cost[next] || (candidate.0 == cost[next] && candidate.1 < other[next]) {
            cost[next] = candidate.0;
            other[next] = candidate.1;
        }
    };
    for row in 0..rows {
        for column in 0..columns {
            let index = row * columns + column;
            if row == 0 && column == 0 {
                continue;
            }
            if row > 0 {
                let previous = (row - 1) * columns + column;
                let is_other = u32::from(!ref_mask[row - 1]);
                relax(&mut cost, &mut other, previous, index, 1, is_other);
            }
            if column > 0 {
                let previous = row * columns + column - 1;
                let is_other = u32::from(!hyp_mask[column - 1]);
                relax(&mut cost, &mut other, previous, index, 1, is_other);
            }
            if row > 0 && column > 0 {
                let previous = (row - 1) * columns + column - 1;
                let mismatch = u32::from(reference[row - 1] != hypothesis[column - 1]);
                let is_other =
                    u32::from(mismatch == 1 && !ref_mask[row - 1] && !hyp_mask[column - 1]);
                relax(&mut cost, &mut other, previous, index, mismatch, is_other);
            }
        }
    }
    u64::from(other[rows * columns - 1])
}

fn keyterm_language(item: &Item) -> String {
    item.reference
        .segments
        .first()
        .map_or_else(|| "und".to_owned(), |segment| segment.language.clone())
}

/// Builds per-system/language key-term reports from a saved run.
#[must_use]
pub fn keyterm_reports(
    corpus: &Corpus,
    run: &RunRecord,
    systems: &[String],
    split: Option<Split>,
) -> Vec<KeytermLanguageReport> {
    let mut reports = Vec::new();
    for system in systems {
        let mut by_language: BTreeMap<String, LanguageAccumulator> = BTreeMap::new();
        for item in &corpus.items {
            if split.is_some_and(|split| item.split != split)
                || item.reference.kind != ReferenceKind::HumanVerified
                || item.keyterms.is_none()
            {
                continue;
            }
            let Some(metadata) = &item.keyterms else {
                continue;
            };
            let language = keyterm_language(item);
            let accumulator = by_language.entry(language.clone()).or_default();
            if metadata.kind == KeytermKind::Term {
                accumulator.term_items += 1;
            } else {
                accumulator.distractor_items += 1;
            }
            for condition in [
                KeytermCondition::None,
                KeytermCondition::Own,
                KeytermCondition::Long,
            ] {
                let Some(result) = run.keyterm_result(system, &item.id, condition) else {
                    accumulator.add_missing(condition);
                    continue;
                };
                let Some(metrics) = keyterm_item_metrics(
                    item,
                    result,
                    corpus,
                    &run.keyterm_policy,
                    condition,
                    &language,
                ) else {
                    accumulator.add_missing(condition);
                    continue;
                };
                accumulator.add_condition(condition, &metrics);
                if let Some(latency) = result.latency_ms {
                    accumulator.add_latency(condition, &item.id, latency);
                }
            }
        }
        for (language, accumulator) in by_language {
            reports.push(accumulator.into_report(system.clone(), language));
        }
    }
    reports
}

/// Summarizes added terms for one system and condition across selected items.
#[must_use]
pub fn keyterm_added_summary(
    corpus: &Corpus,
    run: &RunRecord,
    system: &str,
    split: Option<Split>,
    condition: KeytermCondition,
) -> Option<KeytermAddedSummary> {
    let mut expected_items = 0_usize;
    let mut items = 0_usize;
    let mut missing_items = 0_usize;
    let mut added_terms = 0_usize;
    let mut clips_with_added_terms = 0_usize;
    for item in &corpus.items {
        if split.is_some_and(|split| item.split != split)
            || item.reference.kind != ReferenceKind::HumanVerified
            || item.keyterms.is_none()
        {
            continue;
        }
        expected_items += 1;
        let Some(result) = run.keyterm_result(system, &item.id, condition) else {
            missing_items += 1;
            continue;
        };
        let Some(metrics) = keyterm_item_metrics(
            item,
            result,
            corpus,
            &run.keyterm_policy,
            condition,
            &keyterm_language(item),
        ) else {
            missing_items += 1;
            continue;
        };
        items += 1;
        added_terms += metrics.added_terms;
        if metrics.added_terms > 0 {
            clips_with_added_terms += 1;
        }
    }
    (expected_items > 0).then_some(KeytermAddedSummary {
        expected_items,
        items,
        missing_items,
        added_terms,
        clips_with_added_terms,
        added_clip_share: (items > 0).then_some(clips_with_added_terms as f64 / items as f64),
    })
}

#[derive(Default)]
struct LanguageAccumulator {
    term_items: usize,
    distractor_items: usize,
    metrics: BTreeMap<KeytermCondition, Accumulator>,
    latencies: BTreeMap<KeytermCondition, BTreeMap<String, u64>>,
}

impl LanguageAccumulator {
    fn add_condition(&mut self, condition: KeytermCondition, item: &KeytermItemMetrics) {
        let target = self.metrics.entry(condition).or_default();
        target.items += 1;
        target.spoken_terms += item.spoken_terms;
        target.terms_found += item.terms_found;
        target.added_terms += item.added_terms;
        if item.added_terms > 0 {
            target.clips_with_added_terms += 1;
        }
        target.other_word_errors += item.other_word_errors;
        target.other_ref_words += item.other_ref_words;
    }

    fn add_missing(&mut self, condition: KeytermCondition) {
        self.metrics.entry(condition).or_default().missing_items += 1;
    }

    fn add_latency(&mut self, condition: KeytermCondition, item_id: &str, latency_ms: u64) {
        self.latencies
            .entry(condition)
            .or_default()
            .insert(item_id.to_owned(), latency_ms);
    }

    fn into_report(self, system: String, language: String) -> KeytermLanguageReport {
        let convert = |condition: KeytermCondition| {
            let value = self.metrics.get(&condition).cloned().unwrap_or_default();
            let mut result = KeytermMetrics {
                items: value.items,
                missing_items: value.missing_items,
                spoken_terms: value.spoken_terms,
                terms_found: value.terms_found,
                terms_found_share: (value.spoken_terms > 0)
                    .then_some(value.terms_found as f64 / value.spoken_terms as f64),
                added_terms: value.added_terms,
                clips_with_added_terms: value.clips_with_added_terms,
                added_clip_share: (value.items > 0)
                    .then_some(value.clips_with_added_terms as f64 / value.items as f64),
                other_word_errors: value.other_word_errors,
                other_ref_words: value.other_ref_words,
                other_wer: (value.other_ref_words > 0)
                    .then_some(value.other_word_errors as f64 / value.other_ref_words as f64),
            };
            if result.spoken_terms == 0 {
                result.terms_found_share = None;
            }
            if result.items == 0 {
                result.added_clip_share = None;
            }
            if result.other_ref_words == 0 {
                result.other_wer = None;
            }
            result
        };
        let speed = speed_summary(
            self.latencies.get(&KeytermCondition::None),
            self.latencies.get(&KeytermCondition::Long),
        );
        KeytermLanguageReport {
            system,
            language,
            term_items: self.term_items,
            distractor_items: self.distractor_items,
            none: convert(KeytermCondition::None),
            own: convert(KeytermCondition::Own),
            long: convert(KeytermCondition::Long),
            speed,
        }
    }
}

#[derive(Clone, Default)]
struct Accumulator {
    items: usize,
    missing_items: usize,
    spoken_terms: usize,
    terms_found: usize,
    added_terms: usize,
    clips_with_added_terms: usize,
    other_word_errors: u64,
    other_ref_words: u64,
}

fn speed_summary(
    none: Option<&BTreeMap<String, u64>>,
    long: Option<&BTreeMap<String, u64>>,
) -> Option<KeytermSpeed> {
    let none = none?;
    let long = long?;
    let paired: Vec<(u64, u64)> = none
        .iter()
        .filter_map(|(item_id, none_ms)| long.get(item_id).map(|long_ms| (*none_ms, *long_ms)))
        .collect();
    if paired.is_empty() {
        return None;
    }
    let count = paired.len();
    let none_mean = paired.iter().map(|(value, _)| *value).sum::<u64>() as f64 / count as f64;
    let long_mean = paired.iter().map(|(_, value)| *value).sum::<u64>() as f64 / count as f64;
    Some(KeytermSpeed {
        items: count,
        none_mean_latency_ms: none_mean,
        long_mean_latency_ms: long_mean,
        extra_mean_latency_ms: long_mean - none_mean,
        ratio: (none_mean > 0.0).then_some(long_mean / none_mean),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CapturedTranscript, SystemResult};
    use crate::manifest::{
        Access, AudioSource, KeytermMetadata, KeytermTerm, License, Origin, Reference, Segment,
        Source, Tags,
    };
    use crate::runner::{EvaluationMode, LanguageMode, ModelKind, ModelSpec, ModelStage};
    use std::collections::{BTreeMap, BTreeSet};

    fn item(id: &str, language: &str, text: &str, keyterms: Option<KeytermMetadata>) -> Item {
        Item {
            id: id.into(),
            domain: "keyterms".into(),
            session: format!("s-{id}"),
            split: Split::Test,
            access: Access::Restricted,
            origin: Origin::Natural,
            source_id: Some("synthetic".into()),
            allowed_uses: None,
            speaker_count: Some(1),
            tags: Tags::default(),
            audio: AudioSource {
                path: format!("audio/{id}.wav"),
                url: None,
                sha256: "a".repeat(64),
                variants: BTreeMap::new(),
            },
            source: None,
            license: License {
                spdx: "LicenseRef-synthetic".into(),
                url: String::new(),
                attribution: "Synthetic".into(),
            },
            reference: Reference {
                kind: ReferenceKind::HumanVerified,
                segments: vec![Segment {
                    language: language.into(),
                    text: text.into(),
                    speaker: None,
                    start_ms: None,
                    end_ms: None,
                    words: None,
                }],
                file: None,
            },
            keyterms,
        }
    }

    fn corpus() -> Corpus {
        Corpus {
            schema: 2,
            version: "keyterms-1".into(),
            sources: BTreeMap::from([(
                "synthetic".into(),
                Source {
                    allowed_uses: vec![
                        crate::manifest::AllowedUse::Evaluation,
                        crate::manifest::AllowedUse::Tuning,
                    ],
                },
            )]),
            items: vec![
                item(
                    "term-en",
                    "en",
                    "take metformin with food",
                    Some(KeytermMetadata {
                        kind: KeytermKind::Term,
                        terms: vec![KeytermTerm {
                            term: "metformin".into(),
                            alternates: vec!["metformine".into()],
                        }],
                    }),
                ),
                item(
                    "distractor-en",
                    "en",
                    "the cat met for men",
                    Some(KeytermMetadata {
                        kind: KeytermKind::Distractor,
                        terms: vec![KeytermTerm {
                            term: "metformin".into(),
                            alternates: vec![],
                        }],
                    }),
                ),
            ],
            coverage: None,
            subsets: BTreeMap::new(),
        }
    }

    fn result(text: &str, latency_ms: Option<u64>) -> SystemResult {
        SystemResult {
            transcript: Some(text.into()),
            error: None,
            chunks: vec![CapturedTranscript {
                index: 0,
                language: Some("en".into()),
                text: text.into(),
                words: Vec::new(),
                qa_utterances: Vec::new(),
            }],
            latency_ms,
            audio_ms: Some(1_000),
        }
    }

    fn run_for(corpus: &Corpus, policy: KeytermEvaluationPolicy) -> RunRecord {
        let none: BTreeMap<String, SystemResult> = BTreeMap::from([
            (
                "term-en".into(),
                result("take metformin with food", Some(100)),
            ),
            (
                "distractor-en".into(),
                result("the cat met for men", Some(100)),
            ),
        ]);
        let own: BTreeMap<String, SystemResult> = BTreeMap::from([
            (
                "term-en".into(),
                result("take metformin with food", Some(120)),
            ),
            (
                "distractor-en".into(),
                result("the cat met for men", Some(120)),
            ),
        ]);
        let long: BTreeMap<String, SystemResult> = BTreeMap::from([
            (
                "term-en".into(),
                result("take metformin with food", Some(300)),
            ),
            (
                "distractor-en".into(),
                result("the cat metformin for men", Some(320)),
            ),
        ]);
        RunRecord {
            corpus_version: corpus.version.clone(),
            corpus_commit: None,
            item_ids: corpus.items.iter().map(|item| item.id.clone()).collect(),
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Single,
            language_mode: LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: vec![ModelSpec {
                name: "qwen3".into(),
                kind: ModelKind::Primary,
                version: "test".into(),
                url: "http://example.test".into(),
                weight: 1.0,
                languages: None,
                manifest: None,
            }],
            allowed_uses: corpus.recorded_uses(),
            excluded_by_allowed_uses: Vec::new(),
            systems: BTreeMap::from([("qwen3".into(), none)]),
            e2e_failed_items: BTreeSet::new(),
            diarization: BTreeMap::new(),
            keyterm_policy: policy,
            keyterm_results: BTreeMap::from([(
                "qwen3".into(),
                BTreeMap::from([
                    (
                        "term-en".into(),
                        BTreeMap::from([
                            (KeytermCondition::Own, own["term-en"].clone()),
                            (KeytermCondition::Long, long["term-en"].clone()),
                        ]),
                    ),
                    (
                        "distractor-en".into(),
                        BTreeMap::from([
                            (KeytermCondition::Own, own["distractor-en"].clone()),
                            (KeytermCondition::Long, long["distractor-en"].clone()),
                        ]),
                    ),
                ]),
            )]),

            e2e_failed_conditions: BTreeMap::new(),
        }
    }

    #[test]
    fn added_terms_ignore_reference_spoken_and_expected_alternate_spellings() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../eval/corpus/keyterms-v1.json");
        let mut real_corpus = Corpus::load(&path).unwrap();
        for item in &mut real_corpus.items {
            item.reference.kind = ReferenceKind::HumanVerified;
        }
        let policy = KeytermEvaluationPolicy {
            accept_alternate_spellings: true,
            ..KeytermEvaluationPolicy::default()
        };
        for (id, language) in [("kt-en-term-01", "en"), ("kt-fr-term-01", "fr")] {
            let item = real_corpus.items.iter().find(|item| item.id == id).unwrap();
            let text = item.reference.segments[0].text.clone();
            let metrics = keyterm_item_metrics(
                item,
                &result(&text, None),
                &real_corpus,
                &policy,
                KeytermCondition::Own,
                language,
            )
            .unwrap();
            assert_eq!(metrics.terms_found, 1, "{id}");
            assert_eq!(metrics.added_terms, 0, "{id}");
        }

        let mut corpus = corpus();
        corpus.items[0].reference.segments[0].text = "take metformin and insulin with food".into();
        let metrics = keyterm_item_metrics(
            &corpus.items[0],
            &result("take metformin and insulin with food", None),
            &corpus,
            &policy,
            KeytermCondition::Own,
            "en",
        )
        .unwrap();
        assert_eq!(metrics.added_terms, 0);
    }

    #[test]
    fn partial_missing_long_results_are_counted_and_latency_is_paired_by_item() {
        let corpus = corpus();
        let mut run = run_for(&corpus, KeytermEvaluationPolicy::default());
        run.keyterm_results
            .get_mut("qwen3")
            .unwrap()
            .get_mut("distractor-en")
            .unwrap()
            .remove(&KeytermCondition::Long);
        let reports = keyterm_reports(&corpus, &run, &["qwen3".to_owned()], Some(Split::Test));
        let report = &reports[0];
        assert_eq!(report.long.items, 1);
        assert_eq!(report.long.missing_items, 1);
        assert_eq!(report.none.items, 2);
        assert_eq!(report.none.missing_items, 0);
        let speed = report.speed.as_ref().unwrap();
        assert_eq!(speed.items, 1);
        assert_eq!(speed.none_mean_latency_ms, 100.0);
        assert_eq!(speed.long_mean_latency_ms, 300.0);
        assert_eq!(speed.extra_mean_latency_ms, 200.0);

        let summary = keyterm_added_summary(
            &corpus,
            &run,
            "qwen3",
            Some(Split::Test),
            KeytermCondition::Long,
        )
        .unwrap();
        assert_eq!(summary.expected_items, 2);
        assert_eq!(summary.items, 1);
        assert_eq!(summary.missing_items, 1);
        assert_eq!(summary.added_terms, 0);

        run.keyterm_results.clear();
        let summary = keyterm_added_summary(
            &corpus,
            &run,
            "qwen3",
            Some(Split::Test),
            KeytermCondition::Long,
        )
        .unwrap();
        assert_eq!(summary.expected_items, 2);
        assert_eq!(summary.items, 0);
        assert_eq!(summary.missing_items, 2);
        assert_eq!(summary.added_clip_share, None);
    }

    #[test]
    fn long_list_truncates_to_the_shared_total_character_limit() {
        let mut corpus = corpus();
        corpus.items.clear();
        for index in 0..30 {
            let term = format!("verylongterm{:02}{}", index, "x".repeat(80));
            corpus.items.push(item(
                &format!("item-{index}"),
                "en",
                "hello",
                Some(KeytermMetadata {
                    kind: KeytermKind::Term,
                    terms: vec![KeytermTerm {
                        term: term.clone(),
                        alternates: vec![format!("{term}alt")],
                    }],
                }),
            ));
        }
        let policy = KeytermEvaluationPolicy {
            accept_alternate_spellings: true,
            ..KeytermEvaluationPolicy::default()
        };
        let long =
            keyterm_entries(&corpus.items[0], KeytermCondition::Long, &corpus, &policy).unwrap();
        assert!(sap_domain::validate_keyterms(&long).is_ok());
        let total: usize = long
            .iter()
            .flat_map(KeytermEntry::variants)
            .map(|spelling| spelling.chars().count())
            .sum();
        assert!(total <= sap_domain::MAX_KEYTERMS_TOTAL_CHARS, "{total}");
        assert!(long.len() < 30);
    }

    #[test]
    fn placeholder_model_generated_items_are_unmeasured_for_keyterms() {
        let mut corpus = corpus();
        for item in &mut corpus.items {
            item.reference.kind = ReferenceKind::ModelGenerated;
        }
        let run = run_for(&corpus, KeytermEvaluationPolicy::default());
        assert!(
            keyterm_reports(&corpus, &run, &["qwen3".to_owned()], Some(Split::Test)).is_empty()
        );
        assert!(
            keyterm_added_summary(
                &corpus,
                &run,
                "qwen3",
                Some(Split::Test),
                KeytermCondition::Long
            )
            .is_none()
        );
    }

    #[test]
    fn policy_validates_long_list_size_and_defaults_off() {
        let policy = KeytermEvaluationPolicy::default();
        assert!(!policy.accept_alternate_spellings);
        assert_eq!(policy.long_list_size, 128);
        assert!(policy.validate().is_ok());
        assert!(
            KeytermEvaluationPolicy {
                long_list_size: 0,
                ..policy.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            KeytermEvaluationPolicy {
                long_list_size: 129,
                ..policy
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn entries_run_none_own_and_capped_long_list() {
        let corpus = corpus();
        let item = &corpus.items[0];
        let policy = KeytermEvaluationPolicy::default();
        assert!(keyterm_entries(item, KeytermCondition::None, &corpus, &policy).is_none());
        assert_eq!(
            keyterm_entries(item, KeytermCondition::Own, &corpus, &policy),
            Some(vec![KeytermEntry::Plain("metformin".into())])
        );
        let long = keyterm_entries(item, KeytermCondition::Long, &corpus, &policy).unwrap();
        assert_eq!(long.len(), 128);
        assert_eq!(long[0], KeytermEntry::Plain("metformin".into()));
        let keys: BTreeSet<String> = long
            .iter()
            .map(|entry| entry.canonical().to_ascii_lowercase())
            .collect();
        assert_eq!(keys.len(), long.len());
        assert!(keys.contains("acetaminophen"));

        let mut alternate_policy = policy.clone();
        alternate_policy.accept_alternate_spellings = true;
        let own = keyterm_entries(item, KeytermCondition::Own, &corpus, &alternate_policy).unwrap();
        assert_eq!(
            own,
            vec![KeytermEntry::Group {
                keys: vec!["metformin".into(), "metformine".into()]
            }]
        );
        let smaller = KeytermEvaluationPolicy {
            accept_alternate_spellings: false,
            long_list_size: 10,
        };
        assert_eq!(
            keyterm_entries(item, KeytermCondition::Long, &corpus, &smaller)
                .unwrap()
                .len(),
            10
        );
    }

    #[test]
    fn alternate_spellings_count_only_when_policy_allows() {
        let corpus = corpus();
        let item = &corpus.items[0];
        let hypothesis = result("take metformine with food", None);
        let strict = keyterm_item_metrics(
            item,
            &hypothesis,
            &corpus,
            &KeytermEvaluationPolicy::default(),
            KeytermCondition::Own,
            "en",
        )
        .unwrap();
        assert_eq!(strict.spoken_terms, 1);
        assert_eq!(strict.terms_found, 0);

        let allowed = KeytermEvaluationPolicy {
            accept_alternate_spellings: true,
            ..KeytermEvaluationPolicy::default()
        };
        let lenient = keyterm_item_metrics(
            item,
            &hypothesis,
            &corpus,
            &allowed,
            KeytermCondition::Own,
            "en",
        )
        .unwrap();
        assert_eq!(lenient.terms_found, 1);
        assert_eq!(lenient.added_terms, 0);
    }

    #[test]
    fn own_alternate_with_default_policy_is_missed_but_not_added_wrongly() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../eval/corpus/keyterms-v1.json");
        let corpus = Corpus::load(&path).unwrap();
        let item = corpus
            .items
            .iter()
            .find(|item| item.id == "kt-en-term-01")
            .unwrap();
        let metrics = keyterm_item_metrics(
            item,
            &result("Take metformine with food every morning.", None),
            &corpus,
            &KeytermEvaluationPolicy::default(),
            KeytermCondition::Own,
            "en",
        )
        .unwrap();
        assert_eq!(metrics.spoken_terms, 1);
        assert_eq!(metrics.terms_found, 0);
        assert_eq!(metrics.added_terms, 0);
    }

    #[test]
    fn reports_found_added_other_errors_and_speed_by_language() {
        let corpus = corpus();
        let run = run_for(&corpus, KeytermEvaluationPolicy::default());
        let reports = keyterm_reports(&corpus, &run, &["qwen3".to_owned()], Some(Split::Test));
        assert_eq!(reports.len(), 1);
        let report = &reports[0];
        assert_eq!(report.system, "qwen3");
        assert_eq!(report.language, "en");
        assert_eq!(report.term_items, 1);
        assert_eq!(report.distractor_items, 1);
        assert_eq!(report.none.terms_found, 1);
        assert_eq!(report.none.terms_found_share, Some(1.0));
        assert_eq!(report.none.added_terms, 0);
        assert_eq!(report.none.clips_with_added_terms, 0);
        assert_eq!(report.none.added_clip_share, Some(0.0));
        assert_eq!(report.none.other_word_errors, 0);
        assert_eq!(report.long.added_terms, 1);
        assert_eq!(report.long.clips_with_added_terms, 1);
        assert_eq!(report.long.added_clip_share, Some(0.5));
        let speed = report.speed.as_ref().unwrap();
        assert_eq!(speed.items, 2);
        assert_eq!(speed.none_mean_latency_ms, 100.0);
        assert_eq!(speed.long_mean_latency_ms, 310.0);
        assert_eq!(speed.extra_mean_latency_ms, 210.0);
        assert_eq!(speed.ratio, Some(3.1));
    }

    #[test]
    fn other_word_errors_ignore_keyterm_tokens_and_detect_regressions() {
        let corpus = corpus();
        let item = &corpus.items[0];
        let policy = KeytermEvaluationPolicy::default();
        let clean = keyterm_item_metrics(
            item,
            &result("take metformin with food", None),
            &corpus,
            &policy,
            KeytermCondition::Own,
            "en",
        )
        .unwrap();
        assert_eq!(clean.other_word_errors, 0);
        assert_eq!(clean.other_ref_words, 3);

        let worse = keyterm_item_metrics(
            item,
            &result("take metformin with bad food", None),
            &corpus,
            &policy,
            KeytermCondition::Own,
            "en",
        )
        .unwrap();
        assert_eq!(worse.other_word_errors, 1);
        assert_eq!(worse.other_ref_words, 3);

        let extra_term = keyterm_item_metrics(
            item,
            &result("take metformin with food acetaminophen", None),
            &corpus,
            &policy,
            KeytermCondition::Long,
            "en",
        )
        .unwrap();
        assert_eq!(extra_term.added_terms, 1);
        assert_eq!(extra_term.other_word_errors, 0);
    }

    #[test]
    fn added_summary_counts_terms_and_affected_clips() {
        let corpus = corpus();
        let run = run_for(&corpus, KeytermEvaluationPolicy::default());
        let summary = keyterm_added_summary(
            &corpus,
            &run,
            "qwen3",
            Some(Split::Test),
            KeytermCondition::Long,
        )
        .unwrap();
        assert_eq!(summary.items, 2);
        assert_eq!(summary.added_terms, 1);
        assert_eq!(summary.clips_with_added_terms, 1);
        assert_eq!(summary.added_clip_share, Some(0.5));
        assert!(
            keyterm_added_summary(
                &corpus,
                &run,
                "qwen3",
                Some(Split::Test),
                KeytermCondition::Own
            )
            .unwrap()
            .added_terms
                == 0
        );
    }
}

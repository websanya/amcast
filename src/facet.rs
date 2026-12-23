//! Compositional facet extraction for voice play queries.
//!
//! Three JSON lexicons (`lexicon/ru.json`, `lexicon/en.json`, `lexicon/pt.json`)
//! describe genre / era / mood / region vocabularies with exact forms plus
//! closed
//! inflection-suffix sets, so short stems like "рок" never match "рокот" and
//! "поп" never matches "популярный". [`parse_facets`] runs a greedy
//! longest-phrase matcher over normalized text and returns the populated
//! [`PlayFacets`] slots, the unmatched *residual* tokens (the Residual Guard)
//! and the number of distinct populated slots. [`build_queries`] turns the
//! facets into ordered canonical EN search candidates for the JS runtime.
//!
//! Runtime overrides: [`load_lexicon_overrides`] reads `*.json` from a
//! directory and merges them ahead of the built-ins (see `--lexicon-dir` /
//! `TONEARM_LEXICON_DIR`).

use std::collections::HashSet;
use std::path::Path;
use std::sync::{LazyLock, RwLock};

use anyhow::Context;
use serde::{Deserialize, Serialize};

// ------------------------------------------------------------ lexicon data

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stem {
    pub stem: String,
    pub suffixes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub kind: String,
    pub canonical: String,
    #[serde(default)]
    pub exact: Vec<String>,
    #[serde(default)]
    pub stems: Vec<Stem>,
    /// Extra trigger forms; single-word forms go to exact_map, multi-word
    /// forms to phrase_map. Normalized (lowercase, ё->е) at load time.
    #[serde(default)]
    pub phrases: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lexicon {
    pub lang: String,
    #[serde(default)]
    pub stop_words: Vec<String>,
    #[serde(default)]
    pub station_words: Vec<String>,
    pub entries: Vec<Entry>,
}

const RU_LEXICON: &str = include_str!("../lexicon/ru.json");
const EN_LEXICON: &str = include_str!("../lexicon/en.json");
const PT_LEXICON: &str = include_str!("../lexicon/pt.json");

const KINDS: [&str; 4] = ["genre", "era", "mood", "region"];

fn parse_lexicons(sources: &[&str]) -> Vec<Lexicon> {
    sources
        .iter()
        .map(|src| {
            serde_json::from_str::<Lexicon>(src)
                .expect("built-in lexicon must parse (deny_unknown_fields enabled)")
        })
        .collect()
}

/// Built-in lexicons, parsed once on first use.
static BUILTIN_LEXICONS: LazyLock<Vec<Lexicon>> =
    LazyLock::new(|| parse_lexicons(&[RU_LEXICON, EN_LEXICON, PT_LEXICON]));

/// User-supplied override lexicons, merged ahead of the built-ins.
static OVERRIDES: RwLock<Vec<Lexicon>> = RwLock::new(Vec::new());

fn validate_lexicon(lex: &Lexicon) -> anyhow::Result<()> {
    if lex.lang.trim().is_empty() {
        anyhow::bail!("lexicon entry without lang");
    }
    for entry in &lex.entries {
        if !KINDS.contains(&entry.kind.as_str()) {
            anyhow::bail!("entry {:?}: unknown kind {:?}", entry.canonical, entry.kind);
        }
        if entry.canonical.trim().is_empty() {
            anyhow::bail!("entry of kind {:?}: empty canonical", entry.kind);
        }
        if entry.exact.is_empty() && entry.stems.is_empty() && entry.phrases.is_empty() {
            anyhow::bail!(
                "entry {:?}: no exact forms, no phrases and no stems",
                entry.canonical
            );
        }
        for stem in &entry.stems {
            if stem.stem.trim().is_empty() {
                anyhow::bail!("entry {:?}: empty stem", entry.canonical);
            }
            if stem.suffixes.is_empty() {
                anyhow::bail!(
                    "entry {:?}: stem {:?} has no suffixes",
                    entry.canonical,
                    stem.stem
                );
            }
        }
    }
    Ok(())
}

/// Reads `*.json` lexicons from `dir`, validates them and stores them behind
/// the override lock (merged ahead of the built-ins by every later
/// [`parse_facets`] call). Directory entries are processed in path order; a
/// single unreadable/malformed file is skipped with a warning instead of
/// discarding the whole override set. Returns the number of lexicons loaded.
pub fn load_lexicon_overrides(dir: &Path) -> anyhow::Result<usize> {
    let read_dir =
        std::fs::read_dir(dir).with_context(|| format!("lexicon dir: {}", dir.display()))?;
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    for entry in read_dir {
        paths.push(entry?.path());
    }
    paths.sort();
    let mut loaded = Vec::new();
    for path in paths {
        let is_json = path.extension().and_then(|e| e.to_str()) == Some("json");
        if !is_json {
            continue;
        }
        // Skip individual bad files with a warning instead of discarding the
        // whole override set on one malformed lexicon.
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("tonearm: skipping lexicon {}: {err}", path.display());
                continue;
            }
        };
        let lex = match serde_json::from_str::<Lexicon>(&text) {
            Ok(lex) => lex,
            Err(err) => {
                eprintln!("tonearm: skipping lexicon {}: {err}", path.display());
                continue;
            }
        };
        if let Err(err) = validate_lexicon(&lex) {
            eprintln!("tonearm: skipping lexicon {}: {err}", path.display());
            continue;
        }
        loaded.push(lex);
    }
    loaded.sort_by(|a, b| a.lang.cmp(&b.lang));
    let count = loaded.len();
    let mut guard = OVERRIDES
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = loaded;
    Ok(count)
}

fn active_lexicons() -> Vec<Lexicon> {
    let mut lexicons = OVERRIDES
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    lexicons.extend(BUILTIN_LEXICONS.iter().cloned());
    lexicons
}

// ------------------------------------------------------------- facet types

/// Facet slots extracted from a voice query; serialized to the JS runtime as
/// `params.facets` (camelCase).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayFacets {
    pub genre: Option<String>,
    pub era: Option<String>,
    pub mood: Option<String>,
    pub region: Option<String>,
    #[serde(default)]
    pub station_requested: bool,
}

#[derive(Debug, Clone)]
pub struct ParsedFacets {
    pub facets: PlayFacets,
    pub residual: Vec<String>,
    pub matched_count: usize,
}

/// Sets a facet slot. Returns `true` when the slot was empty or already held
/// the same canonical value, `false` when it already held a DIFFERENT value
/// (slot overwrite). Callers push the unmatched token(s) to `residual` on
/// `false`, so e.g. "инди рок нулевых" / "панк рок 80х" never silently drop a
/// matched genre — the Residual Guard catches the overwrite.
fn set_slot(facets: &mut PlayFacets, kind: &str, canonical: &str) -> bool {
    let current: Option<&str> = match kind {
        "genre" => facets.genre.as_deref(),
        "era" => facets.era.as_deref(),
        "mood" => facets.mood.as_deref(),
        "region" => facets.region.as_deref(),
        _ => return true,
    };
    let overwrite = matches!(current, Some(existing) if existing != canonical);
    if overwrite {
        return false;
    }
    match kind {
        "genre" => facets.genre = Some(canonical.to_string()),
        "era" => facets.era = Some(canonical.to_string()),
        "mood" => facets.mood = Some(canonical.to_string()),
        "region" => facets.region = Some(canonical.to_string()),
        _ => {}
    }
    true
}

fn matched_slot_count(facets: &PlayFacets) -> usize {
    [
        facets.genre.is_some(),
        facets.era.is_some(),
        facets.mood.is_some(),
        facets.region.is_some(),
    ]
    .iter()
    .filter(|populated| **populated)
    .count()
}

// ------------------------------------------------------------ parse facets

/// Folds a single char for lexicon matching: keeps the ё->е fold and folds
/// Portuguese diacritics to plain letters (á à â ã ä -> a, é ê -> e,
/// í ï -> i, ó ô ö -> o, ú ü -> u, ç -> c), so `lexicon/pt.json` can ship
/// plain-ASCII forms and accented voice text ("forró", "eletrônica",
/// "estação") still matches. Cyrillic passes through untouched.
fn fold_lex_char(c: char) -> char {
    match c {
        'ё' => 'е',
        'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
        'é' | 'ê' | 'è' | 'ë' => 'e',
        'í' | 'ï' | 'ì' | 'î' => 'i',
        'ó' | 'ô' | 'ö' | 'õ' | 'ò' => 'o',
        'ú' | 'ü' | 'ù' | 'û' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        other => other,
    }
}

/// Lowercases and folds a string (ё->е plus PT diacritics) so query tokens
/// and lexicon fields compare identically.
fn fold_lex_str(s: &str) -> String {
    s.to_lowercase().chars().map(fold_lex_char).collect()
}

/// Tokenizes `normalized` (lowercase, ё->е and PT diacritics folded,
/// punctuation already stripped),
/// then greedily matches multi-word exact phrases (2..=4 tokens, longest
/// first), followed by single-token exact / closed-suffix stem matches.
/// Stop words and music filler are skipped; station words set
/// [`PlayFacets::station_requested`]. Everything else lands in `residual`.
pub fn parse_facets(normalized: &str) -> ParsedFacets {
    let text = fold_lex_str(normalized);
    let tokens: Vec<&str> = text.split_whitespace().collect();

    let mut lexicons = active_lexicons();
    // Normalize every lexicon field at load time (lowercase, ё->е and PT
    // diacritics folded) so built-in and override lexicons match tokens
    // identically even when an override ships mixed case, ё or accents.
    for lex in &mut lexicons {
        for w in &mut lex.stop_words {
            *w = fold_lex_str(w);
        }
        for w in &mut lex.station_words {
            *w = fold_lex_str(w);
        }
        for entry in &mut lex.entries {
            for s in &mut entry.exact {
                *s = fold_lex_str(s);
            }
            for phrase in &mut entry.phrases {
                *phrase = fold_lex_str(phrase);
            }
            for stem in &mut entry.stems {
                stem.stem = fold_lex_str(&stem.stem);
                for suf in &mut stem.suffixes {
                    *suf = fold_lex_str(suf);
                }
            }
        }
    }
    let mut stop_words: HashSet<&str> = HashSet::new();
    let mut station_words: HashSet<&str> = HashSet::new();
    let mut phrase_map: Vec<(String, String, String)> = Vec::new();
    let mut exact_map: Vec<(&str, &str, &str)> = Vec::new();
    let mut stem_list: Vec<(&str, &Vec<String>, &str, &str)> = Vec::new();

    for lex in &lexicons {
        stop_words.extend(lex.stop_words.iter().map(String::as_str));
        station_words.extend(lex.station_words.iter().map(String::as_str));
        for entry in &lex.entries {
            // Exact and phrase forms share one split: multi-word forms go to
            // phrase_map, single-word forms to exact_map.
            for form in entry.exact.iter().chain(entry.phrases.iter()) {
                if form.contains(' ') {
                    phrase_map.push((form.clone(), entry.kind.clone(), entry.canonical.clone()));
                } else {
                    exact_map.push((form, &entry.kind, &entry.canonical));
                }
            }
            for stem in &entry.stems {
                stem_list.push((&stem.stem, &stem.suffixes, &entry.kind, &entry.canonical));
            }
        }
    }

    let mut facets = PlayFacets::default();
    let mut residual = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i];
        let mut hit = false;

        // 1. Greedy longest multi-word phrase match (2..=4 tokens).
        let max_len = (tokens.len() - i).min(4);
        for len in (2..=max_len).rev() {
            let phrase = tokens[i..i + len].join(" ");
            if let Some((_, kind, canonical)) = phrase_map.iter().find(|(p, _, _)| p == &phrase) {
                if !set_slot(&mut facets, kind, canonical) {
                    // Slot overwrite: Residual Guard keeps the phrase visible.
                    residual.push(tokens[i..i + len].join(" "));
                }
                i += len;
                hit = true;
                break;
            }
        }
        if hit {
            continue;
        }

        // 2. Stop words and music filler are skipped.
        if stop_words.contains(tok) {
            i += 1;
            continue;
        }

        // 3. Station words flag station_requested.
        if station_words.contains(tok) {
            facets.station_requested = true;
            i += 1;
            continue;
        }

        // 4. Single-token exact match.
        if let Some((_, kind, canonical)) = exact_map.iter().find(|(f, _, _)| f == &tok) {
            if !set_slot(&mut facets, kind, canonical) {
                // Slot overwrite: Residual Guard catches the dropped token.
                residual.push(tok.to_string());
            }
            i += 1;
            continue;
        }

        // 5. Closed-suffix stem match.
        for (stem, suffixes, kind, canonical) in &stem_list {
            if let Some(suffix) = tok.strip_prefix(*stem)
                && suffixes.iter().any(|s| s == suffix)
            {
                if !set_slot(&mut facets, kind, canonical) {
                    // Slot overwrite: Residual Guard catches the dropped token.
                    residual.push(tok.to_string());
                }
                i += 1;
                hit = true;
                break;
            }
        }
        if hit {
            continue;
        }

        // 6. Residual Guard: nothing matched this token.
        residual.push(tok.to_string());
        i += 1;
    }

    let matched_count = matched_slot_count(&facets);
    ParsedFacets {
        facets,
        residual,
        matched_count,
    }
}

// ----------------------------------------------------------- build queries

/// Replaces hyphens with spaces for natural Apple search ("bossa nova",
/// "hip hop", "road trip").
fn natural_form(slug: &str) -> String {
    slug.replace('-', " ")
}

fn era_alias(era: &str) -> Option<&'static str> {
    match era {
        "2000s" => Some("00s"),
        "2010s" => Some("10s"),
        "2020s" => Some("20s"),
        _ => None,
    }
}

fn push_unique(out: &mut Vec<String>, candidate: &str) {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return;
    }
    if !out.iter().any(|e| e.eq_ignore_ascii_case(candidate)) {
        out.push(candidate.to_string());
    }
}

/// P1-2: append `original` as the LAST entry of `out`, then cap at 5. Any
/// earlier case-insensitive duplicate of the original is dropped first and
/// the remaining candidates are capped at 4, so the 5-entry limit can never
/// truncate the original query away (it carries the region/era wording into
/// the plain-search fallback).
fn push_original_last(out: &mut Vec<String>, original: &str) {
    let original = original.trim();
    if original.is_empty() {
        out.truncate(5);
        return;
    }
    out.retain(|e| !e.eq_ignore_ascii_case(original));
    out.truncate(4);
    out.push(original.to_string());
}

/// Ordered canonical EN + original query candidates, deduplicated
/// case-insensitively and capped at 5 entries.
pub fn build_queries(facets: &PlayFacets, original: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let genre = facets.genre.as_deref().map(natural_form);
    let era = facets.era.as_deref().map(natural_form);
    let region = facets.region.as_deref().map(natural_form);
    let mood = facets.mood.as_deref().map(natural_form);

    // Special case demanded by the wire contract: 2000s rock.
    // Only when no region/mood is set, so "русский рок нулевых" or
    // "рок нулевых для бега" keep their region/mood in the general builder.
    if facets.era.as_deref() == Some("2000s")
        && facets.genre.as_deref() == Some("rock")
        && facets.region.is_none()
        && facets.mood.is_none()
    {
        push_unique(&mut out, "2000s rock");
        push_unique(&mut out, "00s rock");
        push_unique(&mut out, "2000s rock essentials");
        push_unique(&mut out, "rock hits 2000");
        push_original_last(&mut out, original);
        return out;
    }

    let combo = |parts: [Option<&str>; 4]| -> String {
        parts.into_iter().flatten().collect::<Vec<&str>>().join(" ")
    };

    // 1. Full combo: region? era? genre? mood?
    let full = combo([
        region.as_deref(),
        era.as_deref(),
        genre.as_deref(),
        mood.as_deref(),
    ]);
    if !full.is_empty() {
        push_unique(&mut out, &full);
    }

    // 2. Short era alias variant (2000s->00s, 2010s->10s, 2020s->20s).
    if let Some(alias) = facets.era.as_deref().and_then(era_alias) {
        let alt = combo([
            region.as_deref(),
            Some(alias),
            genre.as_deref(),
            mood.as_deref(),
        ]);
        push_unique(&mut out, &alt);
    }

    // 3. "<era> <genre> essentials" when era & genre are set and no region.
    if region.is_none()
        && let (Some(era), Some(genre)) = (era.as_deref(), genre.as_deref())
    {
        push_unique(&mut out, &format!("{era} {genre} essentials"));
    }

    // 4. "<genre> hits <year>" / "<genre> <mood>".
    if let Some(genre) = genre.as_deref() {
        if let Some(era) = era.as_deref() {
            let digits = era.trim_end_matches('s');
            let year = if digits.len() == 2 {
                format!("19{digits}")
            } else {
                digits.to_string()
            };
            push_unique(&mut out, &format!("{genre} hits {year}"));
        }
        if let Some(mood) = mood.as_deref() {
            push_unique(&mut out, &format!("{genre} {mood}"));
        }
    }

    // 5. P1-2: original query last — guaranteed to survive the 5-entry cap
    // even when steps 1-4 already filled every slot.
    push_original_last(&mut out, original);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_and_suffix_matching() {
        let pf = parse_facets("рок");
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
        let pf = parse_facets("рока");
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
        let pf = parse_facets("рокот");
        assert_eq!(pf.facets.genre, None);
        assert_eq!(pf.residual, vec!["рокот".to_string()]);
        // "поп" never matches "популярный".
        let pf = parse_facets("популярный");
        assert_eq!(pf.facets.genre, None);
        assert_eq!(pf.residual, vec!["популярный".to_string()]);
    }

    #[test]
    fn multi_word_phrases() {
        let pf = parse_facets("босса нова");
        assert_eq!(pf.facets.genre.as_deref(), Some("bossa-nova"));
        let pf = parse_facets("для бега");
        assert_eq!(pf.facets.mood.as_deref(), Some("running"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        let pf = parse_facets("хип хоп");
        assert_eq!(pf.facets.genre.as_deref(), Some("hip-hop"));
        let pf = parse_facets("пост панк");
        assert_eq!(pf.facets.genre.as_deref(), Some("post-punk"));
    }

    #[test]
    fn regions_eras_and_station_words() {
        let pf = parse_facets("бразильский джаз");
        assert_eq!(pf.facets.region.as_deref(), Some("brazilian"));
        assert_eq!(pf.facets.genre.as_deref(), Some("jazz"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        let pf = parse_facets("русский рок 90х");
        assert_eq!(pf.facets.region.as_deref(), Some("russian"));
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
        assert_eq!(pf.facets.era.as_deref(), Some("90s"));
        let pf = parse_facets("турецкий поп");
        assert_eq!(pf.facets.region.as_deref(), Some("turkish"));
        assert_eq!(pf.facets.genre.as_deref(), Some("pop"));
        let pf = parse_facets("радио рок");
        assert!(pf.facets.station_requested);
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
    }

    #[test]
    fn residual_guard() {
        let pf = parse_facets("queen essentials");
        assert_eq!(
            pf.residual,
            vec!["queen".to_string(), "essentials".to_string()]
        );
        assert_eq!(pf.matched_count, 0);
        let pf = parse_facets("детская площадка");
        assert_eq!(pf.facets.mood.as_deref(), Some("kids"));
        assert_eq!(pf.residual, vec!["площадка".to_string()]);
        let pf = parse_facets("рокот космодрома");
        assert_eq!(
            pf.residual,
            vec!["рокот".to_string(), "космодрома".to_string()]
        );
        assert_eq!(pf.matched_count, 0);
    }

    #[test]
    fn query_order_for_2000s_rock() {
        let facets = PlayFacets {
            genre: Some("rock".to_string()),
            era: Some("2000s".to_string()),
            ..Default::default()
        };
        let queries = build_queries(&facets, "рок нулевых");
        assert_eq!(queries[0], "2000s rock");
        assert_eq!(
            queries,
            vec![
                "2000s rock",
                "00s rock",
                "2000s rock essentials",
                "rock hits 2000",
                "рок нулевых",
            ]
        );
        let facets = PlayFacets {
            genre: Some("rock".to_string()),
            era: Some("2000s".to_string()),
            station_requested: true,
            ..Default::default()
        };
        let queries = build_queries(&facets, "рок нулевых");
        assert_eq!(queries[0], "2000s rock");
    }

    #[test]
    fn query_combos_and_aliases() {
        let facets = PlayFacets {
            region: Some("brazilian".to_string()),
            genre: Some("jazz".to_string()),
            ..Default::default()
        };
        let queries = build_queries(&facets, "бразильский джаз");
        assert_eq!(queries[0], "brazilian jazz");
        let facets = PlayFacets {
            genre: Some("rock".to_string()),
            era: Some("80s".to_string()),
            ..Default::default()
        };
        let queries = build_queries(&facets, "рок 80х");
        assert_eq!(queries[0], "80s rock");
        assert!(queries.contains(&"80s rock essentials".to_string()));
        assert!(queries.contains(&"rock hits 1980".to_string()));
        let facets = PlayFacets {
            genre: Some("indie".to_string()),
            mood: Some("running".to_string()),
            ..Default::default()
        };
        let queries = build_queries(&facets, "инди для бега");
        assert_eq!(queries[0], "indie running");
        let facets = PlayFacets {
            genre: Some("rock".to_string()),
            era: Some("2010s".to_string()),
            ..Default::default()
        };
        let queries = build_queries(&facets, "рок десятых");
        assert_eq!(queries[1], "10s rock");
    }

    #[test]
    fn regression_original_query_survives_query_cap() {
        // P1-2 regression: five generated candidates (full combo, era alias,
        // "<era> <genre> essentials", "<genre> hits <year>", "<genre>
        // <mood>") used to push the original query out of the 5-entry cap;
        // it must stay the LAST entry, and a duplicate of it must not be
        // double-counted.
        let facets = PlayFacets {
            genre: Some("rock".to_string()),
            era: Some("2010s".to_string()),
            mood: Some("running".to_string()),
            ..Default::default()
        };
        let queries = build_queries(&facets, "рок 2010-х для бега");
        assert_eq!(queries.len(), 5);
        assert_eq!(queries[queries.len() - 1], "рок 2010-х для бега");
        // A duplicate of the original is moved to the end, not counted twice.
        let queries = build_queries(&facets, "rock running");
        assert_eq!(queries[queries.len() - 1], "rock running");
        assert_eq!(queries.iter().filter(|q| *q == "rock running").count(), 1);
        // The 2000s-rock special case keeps the same guarantee.
        let facets = PlayFacets {
            genre: Some("rock".to_string()),
            era: Some("2000s".to_string()),
            ..Default::default()
        };
        let queries = build_queries(&facets, "2000s rock");
        assert_eq!(queries[queries.len() - 1], "2000s rock");
        assert_eq!(queries.iter().filter(|q| *q == "2000s rock").count(), 1);
    }

    #[test]
    fn builtin_lexicons_parse_cleanly() {
        for (name, src) in [("ru", RU_LEXICON), ("en", EN_LEXICON), ("pt", PT_LEXICON)] {
            let lex = serde_json::from_str::<Lexicon>(src)
                .unwrap_or_else(|e| panic!("built-in {name} lexicon failed to parse: {e}"));
            validate_lexicon(&lex)
                .unwrap_or_else(|e| panic!("built-in {name} lexicon failed validation: {e}"));
        }
        assert_eq!(BUILTIN_LEXICONS.len(), 3);
    }

    #[test]
    fn regression_russian_rock_2000s_keeps_region() {
        let pf = parse_facets("русский рок нулевых");
        assert_eq!(pf.facets.region.as_deref(), Some("russian"));
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
        assert_eq!(pf.facets.era.as_deref(), Some("2000s"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        let queries = build_queries(&pf.facets, "русский рок нулевых");
        let first = queries.first().map(String::as_str).unwrap_or_default();
        assert!(first.contains("russian"), "queries: {queries:?}");
        assert!(first.contains("2000s"), "queries: {queries:?}");
        assert!(first.contains("rock"), "queries: {queries:?}");
    }

    #[test]
    fn regression_indie_rock_overwrite_hits_residual() {
        let pf = parse_facets("инди рок нулевых");
        assert!(
            !pf.residual.is_empty(),
            "slot overwrite must land in residual"
        );
        assert_eq!(pf.residual, vec!["рок".to_string()]);
    }

    #[test]
    fn regression_jazz_for_sleep() {
        let pf = parse_facets("джаз для сна");
        assert_eq!(pf.facets.genre.as_deref(), Some("jazz"));
        assert_eq!(pf.facets.mood.as_deref(), Some("sleep"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
    }

    #[test]
    fn regression_russian_classical_accusative() {
        let pf = parse_facets("русскую классику");
        assert_eq!(pf.facets.region.as_deref(), Some("russian"));
        assert_eq!(pf.facets.genre.as_deref(), Some("classical"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
    }

    #[test]
    fn regression_turkish_music_90s() {
        let pf = parse_facets("турецкая музыка 90х");
        assert_eq!(pf.facets.region.as_deref(), Some("turkish"));
        assert_eq!(pf.facets.era.as_deref(), Some("90s"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
    }

    #[test]
    fn play_facets_json_without_station_requested() {
        let pf: PlayFacets =
            serde_json::from_str(r#"{"genre":"rock","era":"2000s"}"#).expect("facets JSON");
        assert!(!pf.station_requested);
        let wire = serde_json::to_value(&pf).expect("serialize facets");
        assert_eq!(wire["stationRequested"], serde_json::json!(false));
    }

    // ---------------------------------------------------------- pt-BR lexicon

    #[test]
    fn pt_brazilian_rock_2000s() {
        // "rock brasileiro anos 2000" / "rock brasileiro anos zero":
        // genre + region + era all land, residual stays empty.
        let pf = parse_facets("rock brasileiro anos 2000");
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
        assert_eq!(pf.facets.region.as_deref(), Some("brazilian"));
        assert_eq!(pf.facets.era.as_deref(), Some("2000s"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        assert_eq!(pf.matched_count, 3);
        let pf = parse_facets("rock brasileiro anos zero");
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
        assert_eq!(pf.facets.region.as_deref(), Some("brazilian"));
        assert_eq!(pf.facets.era.as_deref(), Some("2000s"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        // Region set -> general builder leads with "brazilian 2000s rock".
        let queries = build_queries(&pf.facets, "rock brasileiro anos zero");
        assert_eq!(queries[0], "brazilian 2000s rock");
        assert!(queries.contains(&"rock hits 2000".to_string()));
    }

    #[test]
    fn pt_jazz_for_sleep() {
        // "para dormir" / "pra dormir" phrases -> mood sleep.
        let pf = parse_facets("jazz para dormir");
        assert_eq!(pf.facets.genre.as_deref(), Some("jazz"));
        assert_eq!(pf.facets.mood.as_deref(), Some("sleep"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        let pf = parse_facets("jazz pra dormir");
        assert_eq!(pf.facets.genre.as_deref(), Some("jazz"));
        assert_eq!(pf.facets.mood.as_deref(), Some("sleep"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        let queries = build_queries(&pf.facets, "jazz para dormir");
        assert_eq!(queries[0], "jazz sleep");
    }

    #[test]
    fn pt_station_word() {
        let pf = parse_facets("radio rock anos 2000");
        assert!(pf.facets.station_requested);
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
        assert_eq!(pf.facets.era.as_deref(), Some("2000s"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        // Accented station word "estação" folds to the plain "estacao".
        let pf = parse_facets("estação rock brasileiro");
        assert!(pf.facets.station_requested);
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
        assert_eq!(pf.facets.region.as_deref(), Some("brazilian"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
    }

    #[test]
    fn pt_residual_guard() {
        // Unknown token stays visible in residual.
        let pf = parse_facets("jazz da praiana");
        assert_eq!(pf.facets.genre.as_deref(), Some("jazz"));
        assert_eq!(pf.residual, vec!["praiana".to_string()]);
        // Slot overwrite lands in residual, never silently dropped.
        let pf = parse_facets("samba jazz");
        assert_eq!(pf.facets.genre.as_deref(), Some("samba"));
        assert_eq!(pf.residual, vec!["jazz".to_string()]);
        // Close-but-unknown forms do not match: rock has no open-ended stem.
        let pf = parse_facets("rockero");
        assert_eq!(pf.facets.genre, None);
        assert_eq!(pf.residual, vec!["rockero".to_string()]);
    }

    #[test]
    fn pt_accents_fold() {
        // Accented PT forms fold to plain ASCII and match plain-form entries.
        let pf = parse_facets("forró");
        assert_eq!(pf.facets.genre.as_deref(), Some("forro"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        let pf = parse_facets("eletrônica");
        assert_eq!(pf.facets.genre.as_deref(), Some("electronic"));
        let pf = parse_facets("estação sertanejo");
        assert!(pf.facets.station_requested);
        assert_eq!(pf.facets.genre.as_deref(), Some("sertanejo"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        // "música" is a stop word, "brasileira" a region stem.
        let pf = parse_facets("música brasileira");
        assert_eq!(pf.facets.region.as_deref(), Some("brazilian"));
        assert_eq!(pf.matched_count, 1);
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        // Unknown accented token folds on the way into residual too.
        let pf = parse_facets("jazz índio");
        assert_eq!(pf.residual, vec!["indio".to_string()]);
    }

    #[test]
    fn en_ru_no_pt_collision_regression() {
        // Bare PT decade/zero tokens must not fire eras for EN/RU queries.
        let pf = parse_facets("zero");
        assert_eq!(pf.facets.era, None);
        let pf = parse_facets("топ 10 рок");
        assert_eq!(pf.facets.era, None);
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
        let pf = parse_facets("50 cent");
        assert_eq!(pf.facets.era, None);
        // Removed PT stop words survive into residual instead.
        let pf = parse_facets("no doubt");
        assert_eq!(pf.residual, vec!["no".to_string(), "doubt".to_string()]);
    }

    #[test]
    fn pt_folding_covers_all_fields() {
        // Plural station word + genre: every normalized field participates.
        let pf = parse_facets("estações rock");
        assert!(pf.facets.station_requested);
        assert_eq!(pf.facets.genre.as_deref(), Some("rock"));
        assert!(pf.residual.is_empty(), "residual: {:?}", pf.residual);
        // fold_lex_str covers the full PT accent set.
        assert_eq!(fold_lex_str("forró"), "forro");
        assert_eq!(fold_lex_str("eletrônica"), "eletronica");
        assert_eq!(fold_lex_str("estações"), "estacoes");
        assert_eq!(fold_lex_str("canções"), "cancoes");
        assert_eq!(fold_lex_str("niño"), "nino");
        assert_eq!(fold_lex_str("caffè"), "caffe");
    }
}

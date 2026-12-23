use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SemanticRef {
    Mix {
        slug: String,
    },
    PersonalStation,
    DiscoveryStation,
    /// Genre radio station, e.g. `station:genre:lo-fi`.
    GenreStation {
        genre: String,
    },
    ArtistStation {
        target: String,
    },
    SongStation {
        target: String,
    },
    Radio {
        slug: String,
    },
    ReplayLatest,
    ReplayAllTime,
    ReplayYear {
        year: u16,
    },
    ChartTop100Global,
    ChartTop100Country,
    ChartCity {
        city: String,
    },
    ChartGenre {
        genre: String,
    },
    HistoryRecentTracks,
    HistoryRecent,
    HistoryHeavyRotation,
    HistoryRecentlyAdded,
    Mood {
        slug: String,
    },
    Catalog {
        resource: String,
        id: String,
    },
    Library {
        resource: String,
        id: String,
    },
}

/// Static browse categories shared by REST and MCP.
pub const STATIC_BROWSE_CATEGORIES: [&str; 9] = [
    "mixes",
    "stations",
    "radio",
    "replay",
    "charts",
    "history",
    "moods",
    "playlists",
    "genres",
];

/// Parse a parametric browse category: `curator:<kind>:<id>`,
/// `radio-show:<stationId>`, `episodes:<stationId>`. Static categories are
/// passed through lowercased. Explicit validation, no undocumented endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseCategory {
    Static(String),
    Curator { kind: String, id: String },
    RadioShow { station: String },
    Episodes { station: String },
}

impl BrowseCategory {
    const MAX_ID_LEN: usize = 64;

    fn valid_id(seg: &str) -> bool {
        let s = seg.trim();
        !s.is_empty()
            && s.len() <= Self::MAX_ID_LEN
            && s.as_bytes()[0].is_ascii_alphanumeric()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    }

    pub fn parse(raw: &str) -> Result<Self, RefError> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(RefError::Empty);
        }
        if !s.contains(':') {
            let lower = s.to_ascii_lowercase();
            if !STATIC_BROWSE_CATEGORIES.contains(&lower.as_str()) {
                return Err(RefError::InvalidFormat(format!(
                    "unknown browse category: {lower}"
                )));
            }
            return Ok(Self::Static(lower));
        }
        let parts: Vec<&str> = s.split(':').collect();
        match parts[0].to_ascii_lowercase().as_str() {
            "curator" => {
                if parts.len() != 3 {
                    return Err(RefError::InvalidFormat(format!(
                        "curator category must be curator:<kind>:<id>: {s}"
                    )));
                }
                let kind = parts[1].trim().to_ascii_lowercase();
                if kind != "apple-curators" && kind != "curators" {
                    return Err(RefError::InvalidFormat(format!(
                        "unknown curator kind: {kind} (expected apple-curators or curators)"
                    )));
                }
                if !Self::valid_id(parts[2]) {
                    return Err(RefError::InvalidFormat(format!(
                        "invalid curator id segment: {s}"
                    )));
                }
                Ok(Self::Curator {
                    kind,
                    id: parts[2].trim().to_string(),
                })
            }
            "radio-show" | "episodes" => {
                if parts.len() != 2 {
                    return Err(RefError::InvalidFormat(format!(
                        "{} category must be {}:<stationId>",
                        parts[0], parts[0]
                    )));
                }
                if !Self::valid_id(parts[1]) {
                    return Err(RefError::InvalidFormat(format!(
                        "invalid {} station id segment: {s}",
                        parts[0]
                    )));
                }
                let station = parts[1].trim().to_string();
                if parts[0].eq_ignore_ascii_case("radio-show") {
                    Ok(Self::RadioShow { station })
                } else {
                    Ok(Self::Episodes { station })
                }
            }
            other => Err(RefError::UnknownPrefix(other.to_string())),
        }
    }

    pub fn canonical(&self) -> String {
        match self {
            Self::Static(name) => name.clone(),
            Self::Curator { kind, id } => format!("curator:{kind}:{id}"),
            Self::RadioShow { station } => format!("radio-show:{station}"),
            Self::Episodes { station } => format!("episodes:{station}"),
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RefError {
    #[error("empty semantic ref")]
    Empty,
    #[error("unknown semantic ref prefix: {0}")]
    UnknownPrefix(String),
    #[error("invalid semantic ref format: {0}")]
    InvalidFormat(String),
}

/// Normalize plural resource names to their singular form for backwards
/// compatibility: songs -> song, albums -> album, playlists -> playlist,
/// stations -> station, artists -> artist.
fn singularize_resource(name: &str) -> &str {
    match name {
        "songs" => "song",
        "albums" => "album",
        "playlists" => "playlist",
        "stations" => "station",
        "artists" => "artist",
        other => other,
    }
}

impl SemanticRef {
    /// Parse a canonical language-agnostic semantic ref such as:
    /// - `mix:essentials`, `mix:new-music`, `mix:heavy-rotation`, `mix:get-up`, `mix:chill`, `mix:friends`
    /// - `station:personal`, `station:discovery`, `station:genre:<genre>`, `station:artist:<id|name>`, `station:song:<id|name>`
    /// - `radio:apple-music-1`, `radio:hits`, `radio:country`, `radio:club`, `radio:chill`, `radio:musica-uno`
    /// - `replay:latest`, `replay:all-time`, `replay:2024`
    /// - `chart:top100:global`, `chart:top100:country`, `chart:city:<name>`, `chart:genre:<id|name>`
    /// - `history:recent-tracks`, `history:recent`, `history:heavy-rotation`, `history:recently-added`
    /// - `mood:workout`, `mood:focus`, `mood:sleep`, `mood:party`, `mood:road-trip`, `mood:relax`, `mood:kids`
    /// - `catalog:<song|album|playlist|station>:<id>`, `library:<song|album|playlist>:<id>`
    pub fn parse(raw: &str) -> Result<Self, RefError> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(RefError::Empty);
        }
        let (ns, rest) = s
            .split_once(':')
            .ok_or_else(|| RefError::InvalidFormat(s.to_string()))?;
        let ns_l = ns.to_ascii_lowercase();
        let rest_t = rest.trim();
        if rest_t.is_empty() {
            return Err(RefError::InvalidFormat(s.to_string()));
        }
        match ns_l.as_str() {
            "mix" => {
                let lowered = rest_t.to_ascii_lowercase();
                let slug = match lowered.as_str() {
                    "favorites" | "favourites" | "essentials" | "your-essentials" => "essentials",
                    "new" | "new-music" | "new_music" => "new-music",
                    "heavy" | "heavy-rotation" | "heavy_rotation" => "heavy-rotation",
                    "get-up" | "get_up" | "getup" => "get-up",
                    "chill" => "chill",
                    "friends" => "friends",
                    other => other,
                };
                Ok(Self::Mix {
                    slug: slug.to_string(),
                })
            }
            "station" => {
                let low = rest_t.to_ascii_lowercase();
                if low == "personal" || low == "my" {
                    return Ok(Self::PersonalStation);
                }
                if low == "discovery" {
                    return Ok(Self::DiscoveryStation);
                }
                if let Some(genre) = rest_t.strip_prefix("genre:") {
                    let g = genre.trim().to_lowercase();
                    if g.is_empty() {
                        return Err(RefError::InvalidFormat(s.to_string()));
                    }
                    return Ok(Self::GenreStation { genre: g });
                }
                if let Some(target) = rest_t.strip_prefix("artist:") {
                    let t = target.trim();
                    if t.is_empty() {
                        return Err(RefError::InvalidFormat(s.to_string()));
                    }
                    return Ok(Self::ArtistStation {
                        target: t.to_string(),
                    });
                }
                if let Some(target) = rest_t.strip_prefix("song:") {
                    let t = target.trim();
                    if t.is_empty() {
                        return Err(RefError::InvalidFormat(s.to_string()));
                    }
                    return Ok(Self::SongStation {
                        target: t.to_string(),
                    });
                }
                Err(RefError::InvalidFormat(s.to_string()))
            }
            "radio" => Ok(Self::Radio {
                slug: rest_t.to_ascii_lowercase(),
            }),
            "replay" => {
                let low = rest_t.to_ascii_lowercase();
                if low == "latest" || low == "current" {
                    return Ok(Self::ReplayLatest);
                }
                if low == "all-time" || low == "all_time" || low == "alltime" {
                    return Ok(Self::ReplayAllTime);
                }
                if let Ok(year) = low.parse::<u16>()
                    && (2015..=2099).contains(&year)
                {
                    return Ok(Self::ReplayYear { year });
                }
                Err(RefError::InvalidFormat(s.to_string()))
            }
            "chart" => {
                let low = rest_t.to_ascii_lowercase();
                if low == "top100:global" || low == "global" {
                    return Ok(Self::ChartTop100Global);
                }
                if low == "top100:country" || low == "top100" || low == "country" {
                    return Ok(Self::ChartTop100Country);
                }
                if let Some(city) = rest_t.strip_prefix("city:") {
                    let c = city.trim();
                    if c.is_empty() {
                        return Err(RefError::InvalidFormat(s.to_string()));
                    }
                    return Ok(Self::ChartCity {
                        city: c.to_string(),
                    });
                }
                if let Some(genre) = rest_t.strip_prefix("genre:") {
                    let g = genre.trim();
                    if g.is_empty() {
                        return Err(RefError::InvalidFormat(s.to_string()));
                    }
                    return Ok(Self::ChartGenre {
                        genre: g.to_string(),
                    });
                }
                Err(RefError::InvalidFormat(s.to_string()))
            }
            "history" => match rest_t.to_ascii_lowercase().as_str() {
                "recent-tracks" | "recent_tracks" => Ok(Self::HistoryRecentTracks),
                "recent" | "recently-played" => Ok(Self::HistoryRecent),
                "heavy-rotation" | "heavy_rotation" => Ok(Self::HistoryHeavyRotation),
                "recently-added" | "recently_added" => Ok(Self::HistoryRecentlyAdded),
                _ => Err(RefError::InvalidFormat(s.to_string())),
            },
            "mood" => Ok(Self::Mood {
                slug: rest_t.to_ascii_lowercase(),
            }),
            "catalog" | "library" => {
                let (res, id) = rest_t
                    .split_once(':')
                    .ok_or_else(|| RefError::InvalidFormat(s.to_string()))?;
                let res_low = res.trim().to_ascii_lowercase();
                let res_l = singularize_resource(&res_low).to_string();
                let id_t = id.trim();
                if id_t.is_empty()
                    || !matches!(
                        res_l.as_str(),
                        "song" | "album" | "playlist" | "station" | "artist"
                    )
                {
                    return Err(RefError::InvalidFormat(s.to_string()));
                }
                if ns_l == "catalog" {
                    Ok(Self::Catalog {
                        resource: res_l,
                        id: id_t.to_string(),
                    })
                } else {
                    Ok(Self::Library {
                        resource: res_l,
                        id: id_t.to_string(),
                    })
                }
            }
            other => Err(RefError::UnknownPrefix(other.to_string())),
        }
    }

    pub fn canonical(&self) -> String {
        match self {
            Self::Mix { slug } => format!("mix:{slug}"),
            Self::PersonalStation => "station:personal".to_string(),
            Self::DiscoveryStation => "station:discovery".to_string(),
            Self::GenreStation { genre } => format!("station:genre:{genre}"),
            Self::ArtistStation { target } => format!("station:artist:{target}"),
            Self::SongStation { target } => format!("station:song:{target}"),
            Self::Radio { slug } => format!("radio:{slug}"),
            Self::ReplayLatest => "replay:latest".to_string(),
            Self::ReplayAllTime => "replay:all-time".to_string(),
            Self::ReplayYear { year } => format!("replay:{year}"),
            Self::ChartTop100Global => "chart:top100:global".to_string(),
            Self::ChartTop100Country => "chart:top100:country".to_string(),
            Self::ChartCity { city } => format!("chart:city:{city}"),
            Self::ChartGenre { genre } => format!("chart:genre:{genre}"),
            Self::HistoryRecentTracks => "history:recent-tracks".to_string(),
            Self::HistoryRecent => "history:recent".to_string(),
            Self::HistoryHeavyRotation => "history:heavy-rotation".to_string(),
            Self::HistoryRecentlyAdded => "history:recently-added".to_string(),
            Self::Mood { slug } => format!("mood:{slug}"),
            Self::Catalog { resource, id } => format!("catalog:{resource}:{id}"),
            Self::Library { resource, id } => format!("library:{resource}:{id}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_semantic_refs() {
        assert_eq!(
            SemanticRef::parse("mix:favorites").unwrap().canonical(),
            "mix:essentials"
        );
        assert_eq!(
            SemanticRef::parse("mix:heavy-rotation")
                .unwrap()
                .canonical(),
            "mix:heavy-rotation"
        );
        assert_eq!(
            SemanticRef::parse("station:personal").unwrap(),
            SemanticRef::PersonalStation
        );
        assert_eq!(
            SemanticRef::parse("station:discovery").unwrap(),
            SemanticRef::DiscoveryStation
        );
        assert_eq!(
            SemanticRef::parse("station:genre:lo-fi").unwrap(),
            SemanticRef::GenreStation {
                genre: "lo-fi".to_string()
            }
        );
        assert_eq!(
            SemanticRef::parse("station:genre:Jazz")
                .unwrap()
                .canonical(),
            "station:genre:jazz"
        );
        assert!(SemanticRef::parse("station:genre:").is_err());
        assert_eq!(
            SemanticRef::parse("station:genre:r&b").unwrap().canonical(),
            "station:genre:r&b"
        );
        assert!(SemanticRef::parse("station:genre:   ").is_err());
        assert_eq!(
            SemanticRef::parse("station:genre:Джаз")
                .unwrap()
                .canonical(),
            "station:genre:джаз"
        );
        assert_eq!(
            SemanticRef::parse("station:artist:Meschera").unwrap(),
            SemanticRef::ArtistStation {
                target: "Meschera".to_string()
            }
        );
        assert_eq!(
            SemanticRef::parse("radio:hits").unwrap().canonical(),
            "radio:hits"
        );
        assert_eq!(
            SemanticRef::parse("replay:2024").unwrap(),
            SemanticRef::ReplayYear { year: 2024 }
        );
        assert_eq!(
            SemanticRef::parse("replay:all-time").unwrap(),
            SemanticRef::ReplayAllTime
        );
        assert_eq!(
            SemanticRef::parse("chart:top100:global").unwrap(),
            SemanticRef::ChartTop100Global
        );
        assert_eq!(
            SemanticRef::parse("chart:city:Moscow").unwrap(),
            SemanticRef::ChartCity {
                city: "Moscow".to_string()
            }
        );
        assert_eq!(
            SemanticRef::parse("history:recent-tracks").unwrap(),
            SemanticRef::HistoryRecentTracks
        );
        assert_eq!(
            SemanticRef::parse("mood:workout").unwrap().canonical(),
            "mood:workout"
        );
        assert_eq!(
            SemanticRef::parse("catalog:song:12345")
                .unwrap()
                .canonical(),
            "catalog:song:12345"
        );
        assert!(SemanticRef::parse("bogus:123").is_err());
        assert!(SemanticRef::parse("replay:1999").is_err());
    }

    #[test]
    fn plural_resource_names_normalize_to_singular() {
        assert_eq!(
            SemanticRef::parse("catalog:songs:12345").unwrap(),
            SemanticRef::Catalog {
                resource: "song".to_string(),
                id: "12345".to_string(),
            }
        );
        assert_eq!(
            SemanticRef::parse("library:playlists:pl.1").unwrap(),
            SemanticRef::Library {
                resource: "playlist".to_string(),
                id: "pl.1".to_string(),
            }
        );
        assert_eq!(
            SemanticRef::parse("catalog:albums:9").unwrap().canonical(),
            "catalog:album:9"
        );
        assert_eq!(
            SemanticRef::parse("library:stations:st1")
                .unwrap()
                .canonical(),
            "library:station:st1"
        );
        assert_eq!(
            SemanticRef::parse("catalog:artists:a1")
                .unwrap()
                .canonical(),
            "catalog:artist:a1"
        );
        // Already-singular names pass through untouched.
        assert_eq!(
            SemanticRef::parse("catalog:song:7").unwrap().canonical(),
            "catalog:song:7"
        );
        // Unknown resource names are still rejected.
        assert!(SemanticRef::parse("catalog:tracks:1").is_err());
    }

    #[test]
    fn uppercase_plural_resource_normalizes() {
        assert_eq!(
            SemanticRef::parse("catalog:ALBUMS:1").unwrap(),
            SemanticRef::Catalog {
                resource: "album".to_string(),
                id: "1".to_string(),
            }
        );
    }

    // ------------------------------------------------------- P2: browse cats

    #[test]
    fn browse_category_parses_static_and_parametric() {
        assert_eq!(
            BrowseCategory::parse("mixes").unwrap(),
            BrowseCategory::Static("mixes".to_string())
        );
        assert_eq!(BrowseCategory::parse("Radio").unwrap().canonical(), "radio");
        assert_eq!(
            BrowseCategory::parse("curator:apple-curators:359142").unwrap(),
            BrowseCategory::Curator {
                kind: "apple-curators".to_string(),
                id: "359142".to_string(),
            }
        );
        assert_eq!(
            BrowseCategory::parse("curator:curators:abc.123")
                .unwrap()
                .canonical(),
            "curator:curators:abc.123"
        );
        assert_eq!(
            BrowseCategory::parse("radio-show:ra.99").unwrap(),
            BrowseCategory::RadioShow {
                station: "ra.99".to_string()
            }
        );
        assert_eq!(
            BrowseCategory::parse("episodes:RA.42").unwrap().canonical(),
            "episodes:RA.42"
        );
    }

    #[test]
    fn browse_category_rejects_invalid_shapes() {
        // Empty.
        assert!(BrowseCategory::parse("").is_err());
        assert!(BrowseCategory::parse("   ").is_err());
        // Wrong curator kind.
        assert!(BrowseCategory::parse("curator:musicians:1").is_err());
        // Missing/extra segments.
        assert!(BrowseCategory::parse("curator:apple-curators").is_err());
        assert!(BrowseCategory::parse("curator:apple-curators:1:2").is_err());
        assert!(BrowseCategory::parse("radio-show").is_err());
        assert!(BrowseCategory::parse("bogus").is_err());
        assert!(BrowseCategory::parse("radio-show:").is_err());
        assert!(BrowseCategory::parse("radio-show:a:b").is_err());
        assert!(BrowseCategory::parse("episodes:").is_err());
        // Path traversal / unsafe segments.
        assert!(BrowseCategory::parse("curator:curators:../etc").is_err());
        assert!(BrowseCategory::parse("episodes:..%2f").is_err());
        // Oversized id.
        let long_id = "a".repeat(65);
        assert!(BrowseCategory::parse(&format!("radio-show:{long_id}")).is_err());
        // Unknown prefix.
        assert!(BrowseCategory::parse("bogus:1").is_err());
    }

    #[test]
    fn browse_category_curator_is_directory_not_playable() {
        // Curator refs stay directory-only: the semantic-ref player path must
        // never accept them as a playable catalog resource.
        let cat = BrowseCategory::parse("curator:apple-curators:1").unwrap();
        assert_eq!(cat.canonical(), "curator:apple-curators:1");
        assert!(SemanticRef::parse("curator:apple-curators:1").is_err());
        // Episodes normalize to catalog:station refs downstream; the category
        // itself round-trips.
        let ep = BrowseCategory::parse("episodes:ra.7").unwrap();
        assert_eq!(ep.canonical(), "episodes:ra.7");
    }
}

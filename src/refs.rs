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
}

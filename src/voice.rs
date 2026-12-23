//! Voice command routing for thin clients (quasar-bridge, HA Assist,
//! Wyoming). Parses natural-language RU/EN phrases into either a playback
//! start ([`MusicKitService::play`]) or a player control
//! ([`MusicKitService::control`]) and packages the result as a
//! [`VoiceResponse`] the client speaks and attaches to the stream.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::facet::{PlayFacets, build_queries, parse_facets};
use crate::musickit::{ControlRequest, HubState, MusicKitService, PlayRequest, TonearmError};

// ---------------------------------------------------------------- structs

/// `POST /v1/voice` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VoiceRequest {
    pub text: String,
    #[serde(default)]
    pub speaker: Option<String>,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

/// Stream attachment handed back to the client.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VoiceAudio {
    pub url: String,
    pub live: bool,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<String>,
}

/// `POST /v1/voice` reply.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VoiceResponse {
    pub handled: bool,
    #[serde(default)]
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speech: Option<String>,
    #[serde(default)]
    pub speak: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<VoiceAudio>,
    #[serde(default)]
    pub stop: bool,
    #[serde(default)]
    pub suppress_listening: bool,
}

// -------------------------------------------------------------- language

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Ru,
    En,
}

fn is_cyrillic(ch: char) -> bool {
    matches!(ch, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё')
}

fn auto_lang(text: &str) -> Lang {
    if text.chars().any(is_cyrillic) {
        Lang::Ru
    } else {
        Lang::En
    }
}

fn detect_lang(text: &str, explicit: Option<&str>) -> Lang {
    let lang = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    match lang.as_deref() {
        Some(l) if l.starts_with("ru") => Lang::Ru,
        Some(l) if l.starts_with("en") => Lang::En,
        _ => auto_lang(text),
    }
}

fn say(lang: Lang, ru: &str, en: &str) -> String {
    match lang {
        Lang::Ru => ru.to_string(),
        Lang::En => en.to_string(),
    }
}

// ------------------------------------------------------------ text norms

/// Lowercase, punctuation -> spaces, ё -> е, strip leading assistant names
/// ("алиса"/"яндекс") and polite filler ("пожалуйста" at either end).
fn normalize(text: &str) -> String {
    let lowered = text.to_lowercase();
    let mut out = String::with_capacity(lowered.len());
    let mut chars = lowered.chars().peekable();
    let mut prev_digit = false;
    while let Some(ch) = chars.next() {
        let c = if ch == 'ё' { 'е' } else { ch };
        // Hyphenated decades ("80-х", "2000-х") stay joined so they match
        // map keys like "80х" instead of splitting into "80 х".
        if c == '-' && prev_digit && chars.peek().is_some_and(|n| matches!(n, 'х' | 'x')) {
            continue;
        }
        if c.is_alphanumeric() {
            out.push(c);
        } else {
            out.push(' ');
        }
        prev_digit = c.is_ascii_digit();
    }
    let mut words: Vec<&str> = out.split_whitespace().collect();
    if words.first().copied() == Some("алиса") || words.first().copied() == Some("яндекс")
    {
        words.remove(0);
    }
    if words.first().copied() == Some("пожалуйста") {
        words.remove(0);
    }
    if words.last().copied() == Some("пожалуйста") {
        words.pop();
    }
    words.join(" ")
}

// -------------------------------------------------------------- markers

static RE_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|\s)(?:(?:в|на|через|из)\s+)?(?:эппл|еппл|эпл|епл|apple)(?:\s+(?:мьюзик[еуа]?|музик[еуа]?|музык[ауеи]?|music))?(?:\s|$)|(?:^|\s)яблочн(?:ая|ую|ой)\s+музык[ауеи]?(?:\s|$)",
    )
    .expect("RE_MARKER compiles")
});

static RE_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:включи|включить|поставь|поставить|запусти|запустить|сыграй|сыграть|воспроизведи|воспроизвести|найди|найти)\s+",
    )
    .expect("RE_VERB compiles")
});

static RE_VAGUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|\s)(?:что\s+нибудь|чтонибудь|подбери|посоветуй|под\s+настроение|под\s+дождь|какую\s+нибудь|какой\s+нибудь|something|anything|whatever|recommend\w*|suggest\w*)(?:\s|$)",
    )
    .expect("RE_VAGUE compiles")
});

// ------------------------------------------------------- semantic refs

static RE_REPLAY_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:реплей|replay|итоги)(?:\s+года)?(?:\s+за)?\s+(20\d\d)")
        .expect("RE_REPLAY_YEAR compiles")
});

static RE_REPLAY_ALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:реплей|replay)\s+(?:за\s+все\s+время|all\s*time)")
        .expect("RE_REPLAY_ALL compiles")
});

static RE_REPLAY_LATEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\s)(?:реплей|replay|итоги\s+года)(?:\s|$)")
        .expect("RE_REPLAY_LATEST compiles")
});

static RE_CHART_CITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:чарт|топ(?:\s+100)?)\s+город\w*\s+(.+)").expect("RE_CHART_CITY compiles")
});

// Group 1 captures an explicit "групп*/артист*/исполнител*/пев*" keyword (if
// spoken), group 2 the station target; the handler uses group 1 to skip genre
// routing.
static RE_STATION_ART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:станци\w*|радио)\s+(?:(?:в|по)\s+(?:жанр\w*|стил\w*)\s+|жанр\w*\s+|по\s+)?(?:(групп\w*|артист\w*|исполнител\w*|пев(?:ец|ц\w*|иц\w*))\s+)?(.+)",
    )
    .expect("RE_STATION_ART compiles")
});

// ---------------------------------------------------------- kind words

static RE_SHUFFLE_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:вперемешку|перемеша\w*|случайн\w*|шафл\w*|shuffle|random)$")
        .expect("RE_SHUFFLE_WORD compiles")
});

static RE_MY_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:мой|моя|мои|мое|мою|моих)$").expect("RE_MY_WORD compiles"));

static RE_LIBRARY_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:избранн\w*|любим\w*|favorites?|favourites?|liked)$")
        .expect("RE_LIBRARY_WORD compiles")
});

static RE_ALBUM_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^альбом\w*$").expect("RE_ALBUM_WORD compiles"));

static RE_PLAYLIST_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^плейлист\w*$").expect("RE_PLAYLIST_WORD compiles"));

static RE_ARTIST_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:артист|исполнител\w*|групп\w*|artist|band)$").expect("RE_ARTIST_WORD compiles")
});

static RE_SONG_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:песн\w*|трек\w*|song|track|tune)$").expect("RE_SONG_WORD compiles")
});

static RE_MUSIC_FILLER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:музык\w*|music)$").expect("RE_MUSIC_FILLER compiles"));

static RE_VERSION_FILLER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:верси\w*|version)$").expect("RE_VERSION_FILLER compiles"));

static RE_ACOUSTIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:акустическ\w*|acoustic)$").expect("RE_ACOUSTIC compiles"));

static RE_LIVE_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:лайв|live|жив\w*|концертн\w*)$").expect("RE_LIVE_WORD compiles")
});

static RE_REMIX_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:ремикс\w*|remix)$").expect("RE_REMIX_WORD compiles"));

static RE_INSTRUMENTAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:инструментал\w*|минус\w*|instrumental)$").expect("RE_INSTRUMENTAL compiles")
});

// ------------------------------------------------------- library phrase

static RE_LIBRARY_PHRASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\s)(?:heavy\s+rotation|в\s+ротаци\w*)(?:\s|$)")
        .expect("RE_LIBRARY_PHRASE compiles")
});

// --------------------------------------------------------- control cmds

static RE_STATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:что\s+(?:сейчас\s+)?играет|что\s+за\s+(?:трек|песн|музык)\w*|какая\s+(?:песня|песню|музык\w*|музыка)|кто\s+(?:поет|исполняет)|назови\s+(?:трек|песню|песня|музык\w*)|what(?:\s+s)?\s*(?:is\s+)?playing|now\s+playing|what\s+(?:track|song|music)\s+(?:is\s+)?(?:this|playing))",
    )
    .expect("RE_STATE compiles")
});

static RE_SHUFFLE_OFF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:(?:выключи|отключи|останови|убери)\s+(?:перемешивание|шафл)|(?:перемешивание|шафл)\s+(?:выключи|отключи|останови)|без\s+перемешивания|не\s+перемешивай|по\s+порядку|shuffle\s+off|turn\s+off\s+shuffle|no\s+shuffle|in\s+order)",
    )
    .expect("RE_SHUFFLE_OFF compiles")
});

static RE_SHUFFLE_ON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:перемешай|перемешать|перемешивание|вперемешку|шафл|shuffle)")
        .expect("RE_SHUFFLE_ON compiles")
});

static RE_REPEAT_NONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:выключи|отключи|сними|убери)\s+(?:активный\s+)?повтор|повтор\w*\s+(?:выключи|отключи|сними)|без\s+повтора?|repeat\s+off|no\s+repeat",
    )
    .expect("RE_REPEAT_NONE compiles")
});

static RE_REPEAT_ALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"повтор\w*\s+(?:плейлист\w*|все)(?:\s|$)|повторяй\s+(?:плейлист\w*|все)(?:\s|$)|repeat\s+all|repeat\s+everything",
    )
    .expect("RE_REPEAT_ALL compiles")
});

static RE_REPEAT_ONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"повтор\w*\s+(?:трек|песн)|на\s+повтор|включи\s+повтор|повтор\w*\s+включи|repeat\s+(?:one|this|current|track|song)",
    )
    .expect("RE_REPEAT_ONE compiles")
});

static RE_SEEK_START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:перемотай|перемотать|отмотай|отмотать|перемести|вернись|верни)\w*\s+(?:на\s+|с\s+|в\s+)?(?:начал[оа]|началу)|back\s+to\s+(?:the\s+)?(?:start|beginning)|from\s+(?:the\s+)?beginning",
    )

    .expect("RE_SEEK_START compiles")
});

static RE_SEEK_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:перемотай|перемотать|отмотай|отмотать|перемести|rewind|fast\s*forward|forward)\w*",
    )
    .expect("RE_SEEK_VERB compiles")
});

static RE_SEEK_NUM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(\d+)\s*(секунд\w*|минут\w*|мин\w*|час\w*|сек\w*|seconds?|secs?|minutes?|mins?|hours?)?",
    )
    .expect("RE_SEEK_NUM compiles")
});

static RE_SEEK_HALF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"полминут\w*|половин\w*\s+минут\w*").expect("RE_SEEK_HALF compiles")
});

static RE_SEEK_HALF_EN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"half\s+(?:an?\s+)?minute").expect("RE_SEEK_HALF_EN compiles"));

static RE_SEEK_PAIR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"пар\w*\s+минут\w*").expect("RE_SEEK_PAIR compiles"));

static RE_SEEK_MIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\s)минут\w*(?:\s|$)").expect("RE_SEEK_MIN compiles"));

static RE_SEEK_MIN_EN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\s)minutes?(?:\s|$)").expect("RE_SEEK_MIN_EN compiles"));

static RE_SEEK_SEC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\s)секунд\w*(?:\s|$)").expect("RE_SEEK_SEC compiles"));

static RE_SEEK_SEC_EN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\s)seconds?(?:\s|$)").expect("RE_SEEK_SEC_EN compiles"));

static RE_DISLIKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:поставь\s+)?(?:дизлайк|антилайк)(?:\s+(?:этому\s+)?(?:треку|песне))?$|^(?:мне\s+)?не\s+нравится(?:\s+(?:этот\s+трек|эта\s+песня|эта\s+музыка))?$|^не\s+лайк$|^(?:dislike|thumbs\s+down)(?:\s+(?:this\s+)?(?:track|song))?$|^not\s+for\s+me$",
    )
    .expect("RE_DISLIKE compiles")
});

static RE_LOVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:поставь\s+)?лайк(?:\s+(?:этому\s+)?(?:треку|песне))?$|^(?:мне\s+)?нравится(?:\s+(?:этот\s+трек|эта\s+песня|эта\s+музыка))?$|^(?:thumbs\s+up|love\s+(?:it|this(?:\s+song|\s+track)?)|like\s+(?:this\s+(?:song|track)|it))$",
    )
    .expect("RE_LOVE compiles")
});

static RE_LIBRARY_ADD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:добавь|сохрани)(?:\s+(?:этот|текущий))?(?:\s+(?:трек|песню))?\s+(?:в\s+)?(?:медиатеку|библиотеку|избранное|мою\s+музыку)|сохрани\s+(?:этот\s+)?(?:трек|песню)|add\s+(?:this\s+)?(?:track|song|to)\s+(?:to\s+)?(?:my\s+)?(?:library|favorites|favourites|liked)",
    )
    .expect("RE_LIBRARY_ADD compiles")
});

static RE_PLAYLIST_ADD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:добавь|сохрани)(?:\s+(?:этот|текущий))?(?:\s+(?:трек|песню))?\s+в\s+плейлист\s+(.+)|add\s+(?:this\s+)?(?:track|song)?\s*(?:to\s+)?(?:the\s+)?playlist\s+(.+)",
    )
    .expect("RE_PLAYLIST_ADD compiles")
});

static RE_QUEUE_READ: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:что\s+дальше(?:\s+в\s+очереди)?|какие\s+следующие\s+(?:треки|песни)|покажи\s+очередь|что\s+в\s+очереди|what\s+s?\s*(?:next|is\s+next|in\s+the\s+queue)|show\s+(?:the\s+)?queue|next\s+in\s+(?:the\s+)?queue)",
    )
    .expect("RE_QUEUE_READ compiles")
});

// --------------------------------------------------------- sleep timer

static RE_SLEEP_CANCEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:отмени|выключи|отключи|сними|убери)\s+(?:активный\s+|текущий\s+)?таймер\s+сна|таймер\s+сна\s+(?:отмени|выключи|отключи|сними)|без\s+таймера\s+сна|cancel\s+(?:the\s+)?sleep\s+timer|sleep\s+timer\s+(?:off|cancel)|turn\s+off\s+(?:the\s+)?sleep\s+timer",
    )
    .expect("RE_SLEEP_CANCEL compiles")
});

static RE_SLEEP_MIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"таймер\s+сна\s+(?:на\s+)?(\d+)\s*(мин\w*|час\w*|ч(?:\s|$))?")
        .expect("RE_SLEEP_MIN compiles")
});

static RE_SLEEP_OFF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"выключи\s+музык\w*\s+через\s+(\d+)\s*(мин\w*|час\w*|ч(?:\s|$)|сек\w*)?")
        .expect("RE_SLEEP_OFF compiles")
});

static RE_SLEEP_HALF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:таймер\s+сна\s+на|выключи\s+музык\w*\s+через)\s+полчас\w*")
        .expect("RE_SLEEP_HALF compiles")
});

static RE_SLEEP_HOUR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:таймер\s+сна\s+на|выключи\s+музык\w*\s+через)\s+час(?:\s|$)")
        .expect("RE_SLEEP_HOUR compiles")
});

static RE_SLEEP_EN_SET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"sleep\s+timer\s+(?:for\s+)?(\d+)\s*(minutes?|mins?|hours?)?")
        .expect("RE_SLEEP_EN_SET compiles")
});

static RE_SLEEP_EN_OFF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"turn\s+off\s+(?:the\s+)?music\s+in\s+(\d+)\s*(minutes?|mins?|hours?|seconds?)?")
        .expect("RE_SLEEP_EN_OFF compiles")
});

// --------------------------------------------------- generic playback
// Anchored to avoid stealing ordinary conversation while audio is active
// (e.g. "неделю назад", "что было дальше", "let's play a game").

static RE_NEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:включи|поставь)\s+)?(?:следующ(?:ий|ую|ая)\s*(?:трек|песн\w*)?|дальше|пропусти(?:\s+(?:трек|песню))?|next(?:\s+(?:track|song))?|skip(?:\s+(?:this\s+)?(?:track|song))?)$",
    )
    .expect("RE_NEXT compiles")
});

static RE_PREV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:включи|поставь|верни)\s+)?(?:предыдущ(?:ий|ую|ая)\s*(?:трек|песн\w*)?|назад|previous(?:\s+(?:track|song))?|prev(?:\s+(?:track|song))?|go\s+back|back)$",
    )
    .expect("RE_PREV compiles")
});

static RE_RESTART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:включи|поставь|сыграй)\s+)?(?:сначала|заново|с\s+начала|restart(?:\s+(?:track|song))?|start\s+over|from\s+(?:the\s+)?beginning)$",
    )
    .expect("RE_RESTART compiles")
});

static RE_PAUSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:поставь\s+на\s+)?(?:пауза|паузу|притормози|приостанови(?:\s+музык\w*)?|pause(?:\s+(?:the\s+)?music)?)$",
    )
    .expect("RE_PAUSE compiles")
});

static RE_STOP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:стоп|хватит|останови(?:\s+(?:музык\w*|воспроизведение))?|выключи\s+музык\w*|stop(?:\s+(?:the\s+)?(?:music|playback))?)$",
    )
    .expect("RE_STOP compiles")
});

static RE_RESUME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:продолж(?:и|ай)(?:\s+(?:музык\w*|воспроизведение))?|включи\s+(?:обратно|дальше)|возобнови(?:\s+музык\w*)?|resume(?:\s+(?:music|playback))?|continue(?:\s+(?:music|playback))?|unpause|play)$",
    )
    .expect("RE_RESUME compiles")
});

// ------------------------------------------------------ play commands

/// `apple music play X` lead form.
static RE_EN_PLAY_LEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^apple\s+music\s+(?:play|put\s+on)\s+(.+)$").expect("RE_EN_PLAY_LEAD compiles")
});

/// `play X on/in/from apple music` trail form.
static RE_EN_PLAY_TRAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:play|put\s+on)\s+(.+?)\s+(?:on|in|from)\s+apple\s+music\s*$")
        .expect("RE_EN_PLAY_TRAIL compiles")
});

/// Bare `play apple music` / `apple music` -> resume or favorites.
static RE_EN_BARE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:play|put\s+on)\s+apple\s+music$|^apple\s+music$").expect("RE_EN_BARE compiles")
});

/// PT lead form: `apple music toque/toca/coloca/coloque/bota/ponha/poe/reproduza X`.
static RE_PT_PLAY_LEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^apple\s+music\s+(?:toca(?:r)?|toque|coloca(?:r)?|coloque|bota(?:r)?|ponha|p[oõ]e|reproduza|reproduzir)\s+(.+?)(?:\s+por\s+favor)?\s*$",
    )
    .expect("RE_PT_PLAY_LEAD compiles")
});

/// PT trail form: `toque X no/na/pelo/pela (o|a)? apple music (por favor)?`.
static RE_PT_PLAY_TRAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:toca(?:r)?|toque|coloca(?:r)?|coloque|bota(?:r)?|ponha|p[oõ]e|reproduza|reproduzir)\s+(.+?)\s+(?:no|na|pelo|pela)\s+(?:o\s+|a\s+)?apple\s+music(?:\s+por\s+favor)?\s*$")
        .expect("RE_PT_PLAY_TRAIL compiles")
});

/// Bare PT play: `toque (no|na|pelo|pela)? (o|a)? apple music (por favor)?` -> resume or favorites.
static RE_PT_BARE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:toca(?:r)?|toque|coloca(?:r)?|coloque|bota(?:r)?|ponha|p[oõ]e|reproduza|reproduzir)\s+(?:(?:no|na|pelo|pela)\s+)?(?:o\s+|a\s+)?apple\s+music(?:\s+por\s+favor)?\s*$")
        .expect("RE_PT_BARE compiles")
});

// ------------------------------------------------------------ intents

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlayIntent {
    pub ref_str: Option<String>,
    pub query: String,
    pub kind: Option<String>,
    pub shuffle: bool,
    pub version: Option<String>,
    pub resume_or_fav: bool,
    pub queries: Vec<String>,
    pub facets: Option<PlayFacets>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum VoiceControl {
    Next,
    Prev,
    Restart,
    Pause,
    Stop,
    Resume,
    State,
    ShuffleOn,
    ShuffleOff,
    RepeatOne,
    RepeatAll,
    RepeatNone,
    SeekStart,
    SeekDelta(f64),
    Love,
    Dislike,
    LibraryAdd,
    PlaylistAdd(String),
    Queue,
    SleepTimer(u32),
}

fn control_action(ctrl: &VoiceControl) -> &'static str {
    match ctrl {
        VoiceControl::Next => "next",
        VoiceControl::Prev => "prev",
        VoiceControl::Restart | VoiceControl::SeekStart => "seek0",
        VoiceControl::Pause => "pause",
        VoiceControl::Stop => "stop",
        VoiceControl::Resume => "resume",
        VoiceControl::State => "state",
        VoiceControl::ShuffleOn | VoiceControl::ShuffleOff => "shuffle",
        VoiceControl::RepeatOne | VoiceControl::RepeatAll | VoiceControl::RepeatNone => "repeat",
        VoiceControl::SeekDelta(_) => "seek",
        VoiceControl::Love => "love",
        VoiceControl::Dislike => "dislike",
        VoiceControl::LibraryAdd => "library_add",
        VoiceControl::PlaylistAdd(_) => "playlist_add",
        VoiceControl::Queue => "queue",
        VoiceControl::SleepTimer(_) => "sleep_timer",
    }
}

// ------------------------------------------------------ semantic refs

/// RU/EN genre phrases -> canonical genre slug for `station:genre:<g>` refs.
/// Keys are normalized forms (lowercase, ё->е, punctuation -> spaces), the
/// same shape [`normalize`] produces; matching is exact against the whole
/// (filler-stripped) target.
static GENRE_STATION_MAP: &[(&str, &str)] = &[
    ("джаз", "jazz"),
    ("джаза", "jazz"),
    ("джазу", "jazz"),
    ("jazz", "jazz"),
    ("smooth jazz", "smooth jazz"),
    ("смус джаз", "smooth jazz"),
    ("рок", "rock"),
    ("рока", "rock"),
    ("року", "rock"),
    ("rock", "rock"),
    ("classic rock", "classic rock"),
    ("классик рок", "classic rock"),
    ("классический рок", "classic rock"),
    ("indie rock", "indie rock"),
    ("инди рок", "indie rock"),
    ("hard rock", "hard rock"),
    ("хард рок", "hard rock"),
    ("alternative", "alternative"),
    ("альтернатива", "alternative"),
    ("альтернативной", "alternative"),
    ("альтернативная", "alternative"),
    ("punk", "punk"),
    ("панк", "punk"),
    ("панка", "punk"),
    ("metal", "metal"),
    ("металл", "metal"),
    ("метал", "metal"),
    ("металла", "metal"),
    ("металлу", "metal"),
    ("heavy metal", "heavy metal"),
    ("хеви метал", "heavy metal"),
    ("хэви метал", "heavy metal"),
    ("хэви металл", "heavy metal"),
    ("тяжелый метал", "heavy metal"),
    ("тяжелый металл", "heavy metal"),
    ("pop", "pop"),
    ("поп", "pop"),
    ("попса", "pop"),
    ("попсы", "pop"),
    ("k pop", "k-pop"),
    ("кей поп", "k-pop"),
    ("hip hop", "hip-hop"),
    ("хип хоп", "hip-hop"),
    ("rap", "rap"),
    ("рэп", "rap"),
    ("рэпа", "rap"),
    ("реп", "rap"),
    ("репа", "rap"),
    ("r b", "r&b"),
    ("rnb", "r&b"),
    ("ар эн би", "r&b"),
    ("soul", "soul"),
    ("соул", "soul"),
    ("соула", "soul"),
    ("funk", "funk"),
    ("фанк", "funk"),
    ("фанка", "funk"),
    ("electronic", "electronic"),
    ("электронная", "electronic"),
    ("электронной", "electronic"),
    ("электроника", "electronic"),
    ("электроники", "electronic"),
    ("house", "house"),
    ("хаус", "house"),
    ("хауса", "house"),
    ("techno", "techno"),
    ("техно", "techno"),
    ("trance", "trance"),
    ("транс", "trance"),
    ("транса", "trance"),
    ("drum and bass", "drum and bass"),
    ("драм энд бейс", "drum and bass"),
    ("dubstep", "dubstep"),
    ("дабстеп", "dubstep"),
    ("ambient", "ambient"),
    ("эмбиент", "ambient"),
    ("synthwave", "synthwave"),
    ("синтвейв", "synthwave"),
    ("lo fi", "lo-fi"),
    ("lofi", "lo-fi"),
    ("лоу фай", "lo-fi"),
    ("лоуфай", "lo-fi"),
    ("chillout", "chillout"),
    ("чиллаут", "chillout"),
    ("chill", "chill"),
    ("чилл", "chill"),
    ("lounge", "lounge"),
    ("лаунж", "lounge"),
    ("classical", "classical"),
    ("классическая", "classical"),
    ("классической", "classical"),
    ("классики", "classical"),
    ("классика", "classical"),
    ("blues", "blues"),
    ("блюз", "blues"),
    ("блюза", "blues"),
    ("country", "country"),
    ("кантри", "country"),
    ("folk", "folk"),
    ("фолк", "folk"),
    ("indie", "indie"),
    ("инди", "indie"),
    ("reggae", "reggae"),
    ("регги", "reggae"),
    ("chanson", "chanson"),
    ("шансон", "chanson"),
    ("шансона", "chanson"),
    ("soundtrack", "soundtracks"),
    ("soundtracks", "soundtracks"),
    ("саундтрек", "soundtracks"),
    ("саундтреки", "soundtracks"),
    ("disco", "disco"),
    ("диско", "disco"),
    ("latin", "latin"),
    ("латино", "latin"),
    // --- children's music ---
    ("детское", "children's music"),
    ("детские", "children's music"),
    ("детские песни", "children's music"),
    ("childrens", "children's music"),
    ("children s", "children's music"),
    // --- christian / gospel ---
    ("христианская", "christian"),
    ("христианской", "christian"),
    ("госпел", "christian"),
    ("christian", "christian"),
    ("gospel", "christian"),
    // --- dance / EDM ---
    ("танцевальная", "dance"),
    ("танцевальной", "dance"),
    ("танцевальное", "dance"),
    ("дэнс", "dance"),
    ("денс", "dance"),
    ("dance", "dance"),
    ("edm", "dance"),
    ("едм", "dance"),
    // --- holiday ---
    ("праздничная", "holiday"),
    ("праздничной", "holiday"),
    ("новогодняя", "holiday"),
    ("новогодней", "holiday"),
    ("рождественская", "holiday"),
    ("рождественской", "holiday"),
    ("holiday", "holiday"),
    ("christmas", "holiday"),
    // --- singer/songwriter ---
    ("авторская", "singer songwriter"),
    ("авторской", "singer songwriter"),
    ("бардовская", "singer songwriter"),
    ("бардовской", "singer songwriter"),
    ("барды", "singer songwriter"),
    ("singer songwriter", "singer songwriter"),
    // --- acoustic ---
    ("акустика", "acoustic"),
    ("акустики", "acoustic"),
    ("акустическая", "acoustic"),
    ("акустической", "acoustic"),
    ("acoustic", "acoustic"),
    // --- worldwide / world music ---
    ("этно", "worldwide"),
    ("этника", "worldwide"),
    ("этническая", "worldwide"),
    ("этнической", "worldwide"),
    ("мировая", "worldwide"),
    ("мировой", "worldwide"),
    ("world", "worldwide"),
    ("worldwide", "worldwide"),
    // --- dub ---
    ("даб", "dub"),
    ("даба", "dub"),
    ("dub", "dub"),
    ("даб техно", "dub techno"),
    ("dub techno", "dub techno"),
    // --- post-punk ---
    ("пост панк", "post-punk"),
    ("постпанк", "post-punk"),
    ("пост панка", "post-punk"),
    ("post punk", "post-punk"),
    ("postpunk", "post-punk"),
    // --- trip-hop ---
    ("трип хоп", "trip-hop"),
    ("трипхоп", "trip-hop"),
    ("trip hop", "trip-hop"),
    // --- jazz-hop ---
    ("джаз хоп", "jazz-hop"),
    ("jazz hop", "jazz-hop"),
    // --- shoegaze / grunge / ska ---
    ("шугейз", "shoegaze"),
    ("shoegaze", "shoegaze"),
    ("гранж", "grunge"),
    ("гранжа", "grunge"),
    ("grunge", "grunge"),
    ("ска", "ska"),
    ("ska", "ska"),
    // --- bossa nova / afrobeats ---
    ("босса нова", "bossa nova"),
    ("боса нова", "bossa nova"),
    ("bossa nova", "bossa nova"),
    ("афробит", "afrobeats"),
    ("афробитс", "afrobeats"),
    ("afrobeats", "afrobeats"),
    ("afrobeat", "afrobeats"),
    // --- opera / new age ---
    ("опера", "opera"),
    ("оперы", "opera"),
    ("оперная", "opera"),
    ("оперной", "opera"),
    ("opera", "opera"),
    ("нью эйдж", "new age"),
    ("new age", "new age"),
    // --- deep house / progressive rock / psychedelic rock ---
    ("дип хаус", "deep house"),
    ("deep house", "deep house"),
    ("прог рок", "progressive rock"),
    ("прогрессив рок", "progressive rock"),
    ("прогрессивный рок", "progressive rock"),
    ("prog rock", "progressive rock"),
    ("progressive rock", "progressive rock"),
    ("психоделик рок", "psychedelic rock"),
    ("психоделический рок", "psychedelic rock"),
    ("psychedelic rock", "psychedelic rock"),
    // --- indie pop / synth-pop / j-pop / reggaeton ---
    ("инди поп", "indie pop"),
    ("indie pop", "indie pop"),
    ("синтпоп", "synth-pop"),
    ("синт поп", "synth-pop"),
    ("synth pop", "synth-pop"),
    ("synthpop", "synth-pop"),
    ("джей поп", "j-pop"),
    ("j pop", "j-pop"),
    ("jpop", "j-pop"),
    ("реггетон", "reggaeton"),
    ("reggaeton", "reggaeton"),
    // --- instrumental / meditation ---
    ("инструментальная", "instrumental"),
    ("инструментальной", "instrumental"),
    ("инструментал", "instrumental"),
    ("instrumental", "instrumental"),
    ("медитация", "meditation"),
    ("медитации", "meditation"),
    ("медитативная", "meditation"),
    ("meditation", "meditation"),
    // --- russian rock / pop / rap ---
    ("русский рок", "russian rock"),
    ("русского рока", "russian rock"),
    ("russian rock", "russian rock"),
    ("русский поп", "russian pop"),
    ("русская попса", "russian pop"),
    ("russian pop", "russian pop"),
    ("русский рэп", "russian rap"),
    ("русский реп", "russian rap"),
    ("russian rap", "russian rap"),
    // --- decades ---
    ("80х", "80s"),
    ("восьмидесятых", "80s"),
    ("80s", "80s"),
    ("90х", "90s"),
    ("девяностых", "90s"),
    ("90s", "90s"),
    ("2000х", "2000s"),
    ("нулевых", "2000s"),
    ("2000s", "2000s"),
    ("00х", "2000s"),
    ("70х", "70s"),
    ("70s", "70s"),
    ("60х", "60s"),
    ("60s", "60s"),
    ("50х", "50s"),
    ("50s", "50s"),
    ("10х", "2010s"),
    ("10s", "2010s"),
    ("20х", "2020s"),
    ("20s", "2020s"),
];

/// Interpret the tail of a "радио/станцию ..." phrase as a genre station:
/// strip a trailing "музыка/music" filler word, then map the remainder
/// against [`GENRE_STATION_MAP`]. `None` when it is not a known genre.
fn genre_station_ref(target: &str) -> Option<String> {
    let mut words: Vec<&str> = target.split_whitespace().collect();
    if words
        .last()
        .copied()
        .is_some_and(|w| RE_MUSIC_FILLER.is_match(w))
    {
        words.pop();
    }
    let core = words.join(" ");
    if core.is_empty() {
        return None;
    }
    GENRE_STATION_MAP
        .iter()
        .find(|(key, _)| *key == core)
        .map(|(_, genre)| format!("station:genre:{genre}"))
}

/// Named Apple Music radio stations. Matched against the full normalized
/// phrase *before* the "apple music" service marker is stripped, so
/// "включи apple music 1" routes to `radio:apple-music-1` instead of
/// searching for a bare "1".
fn named_radio_station_ref(q: &str) -> Option<String> {
    let hit = |needle: &str| {
        q.match_indices(needle).any(|(idx, _)| {
            let before = q[..idx].chars().next_back();
            let after = q[idx + needle.len()..].chars().next();
            before.is_none_or(|c| !c.is_alphanumeric())
                && after.is_none_or(|c| !c.is_alphanumeric())
        })
    };
    if hit("apple music 1") || hit("радио 1") {
        return Some("radio:apple-music-1".to_string());
    }
    if hit("apple music hits") || hit("радио хит") {
        return Some("radio:hits".to_string());
    }
    if hit("apple music country") || hit("радио кантри") {
        return Some("radio:country".to_string());
    }
    if hit("apple music club") || hit("радио клуб") {
        return Some("radio:club".to_string());
    }
    if hit("apple music chill") || hit("радио чилл") || hit("радио чил") {
        return Some("radio:chill".to_string());
    }
    if hit("apple music musica uno") || hit("musica uno") || hit("музика уно") {
        return Some("radio:musica-uno".to_string());
    }
    None
}

fn match_semantic_ref(q: &str) -> Option<String> {
    if RE_REPLAY_ALL.is_match(q) {
        return Some("replay:all-time".to_string());
    }
    if let Some(caps) = RE_REPLAY_YEAR.captures(q)
        && let Some(year) = caps.get(1)
    {
        return Some(format!("replay:{}", year.as_str()));
    }
    if RE_REPLAY_LATEST.is_match(q) {
        return Some("replay:latest".to_string());
    }
    let has = |needle: &str| q.contains(needle);
    // Collision guard: ambiguous needles ("essentials", "детская") only match
    // when nothing but music filler words surrounds them in the phrase, so
    // "queen essentials" and "детская площадка" do not steal mix/mood refs.
    let core: String = q
        .split_whitespace()
        .filter(|w| !RE_MUSIC_FILLER.is_match(w))
        .collect::<Vec<_>>()
        .join(" ");
    let only = |needle: &str| core == needle;
    if has("станция открытий") || has("станцию открытий") || has("discovery station")
    {
        return Some("station:discovery".to_string());
    }
    if has("моя станция")
        || has("мою станцию")
        || has("моя волна")
        || has("мою волну")
        || has("my station")
    {
        return Some("station:personal".to_string());
    }
    if has("heavy rotation") || has("в ротации") || has("часто слуша") {
        return Some("mix:heavy-rotation".to_string());
    }
    if has("новинк") || has("новой музыки") || has("новая музыка") || has("new music")
    {
        return Some("mix:new-music".to_string());
    }
    if has("бодрый микс") || has("бодрую") || has("get up") {
        return Some("mix:get-up".to_string());
    }
    if has("чилл микс") || has("чил микс") || has("chill mix") {
        return Some("mix:chill".to_string());
    }
    if has("микс друзей") || has("friends mix") {
        return Some("mix:friends".to_string());
    }
    if has("микс избранного") || only("essentials") || has("favorites mix") {
        return Some("mix:essentials".to_string());
    }
    if let Some(radio) = named_radio_station_ref(q) {
        return Some(radio);
    }
    if has("радио хит") || has("music hits") {
        return Some("radio:hits".to_string());
    }
    if has("радио кантри") || has("music country") {
        return Some("radio:country".to_string());
    }
    if has("радио клуб") || has("music club") {
        return Some("radio:club".to_string());
    }
    if has("радио чилл") || has("радио чил") || has("music chill") {
        return Some("radio:chill".to_string());
    }
    if has("musica uno") || has("музика уно") {
        return Some("radio:musica-uno".to_string());
    }
    if has("мировой чарт") || has("топ 100 мир") || has("global top 100") {
        return Some("chart:top100:global".to_string());
    }
    if let Some(caps) = RE_CHART_CITY.captures(q)
        && let Some(name) = caps.get(1)
    {
        let name = name.as_str().trim();
        if !name.is_empty() {
            return Some(format!("chart:city:{name}"));
        }
    }
    if has("чарт") || has("топ 100") {
        return Some("chart:top100:country".to_string());
    }
    if has("недавние треки") || has("недавно слушал") {
        return Some("history:recent-tracks".to_string());
    }
    if has("недавно добавлен") {
        return Some("history:recently-added".to_string());
    }
    if has("для спорта") || has("для трениров") || has("для бега") {
        return Some("mood:workout".to_string());
    }
    if has("для фокуса") || has("для работы") || has("для учебы") {
        return Some("mood:focus".to_string());
    }
    if has("для сна") || has("перед сном") {
        return Some("mood:sleep".to_string());
    }
    if has("для вечеринки") || has("вечеринку") {
        return Some("mood:party".to_string());
    }
    if has("в дорогу") || has("для дороги") {
        return Some("mood:road-trip".to_string());
    }
    if has("для релакса") || has("для отдыха") {
        return Some("mood:relax".to_string());
    }
    if only("детскую") || only("детская") {
        return Some("mood:kids".to_string());
    }
    if let Some(caps) = RE_STATION_ART.captures(q)
        && let Some(target) = caps.get(2)
    {
        let target = target.as_str().trim();
        if !target.is_empty() {
            // An explicit "группы/артист" prefix means artist station, never genre.
            let explicit_artist = caps.get(1).is_some();
            if !explicit_artist && let Some(genre_ref) = genre_station_ref(target) {
                return Some(genre_ref);
            }
            return Some(format!("station:artist:{target}"));
        }
    }
    None
}

// ------------------------------------------------------- play parsing

fn build_intent(q: &str) -> PlayIntent {
    // Compositional Facet Path: when every token is accounted for and at
    // least two facet slots are populated (genre/era/mood/region), route to
    // the JS runtime with structured facets instead of a semantic ref. This
    // runs *before* match_semantic_ref so "радио рок нулевых" never becomes
    // station:artist:рок нулевых. Single-facet legacy shortcuts ("радио
    // джаз", "музыку для сна") fall through to match_semantic_ref untouched.
    let mut kind: Option<&'static str> = None;
    let mut version: Option<&'static str> = None;
    let mut shuffle = false;
    let mut facet_tokens: Vec<&str> = Vec::new();
    for word in q.split_whitespace() {
        if RE_SHUFFLE_WORD.is_match(word) {
            shuffle = true;
        } else if RE_ALBUM_WORD.is_match(word) && kind.is_none() {
            kind = Some("album");
        } else if RE_PLAYLIST_WORD.is_match(word) && kind.is_none() {
            kind = Some("playlist");
        } else if RE_ARTIST_WORD.is_match(word) && kind.is_none() {
            kind = Some("artist");
        } else if RE_SONG_WORD.is_match(word) && kind.is_none() {
            kind = Some("song");
        } else if RE_VERSION_FILLER.is_match(word) {
            // Skip filler word "версию/version".
        } else if RE_ACOUSTIC.is_match(word) && version.is_none() {
            version = Some("acoustic");
        } else if RE_LIVE_WORD.is_match(word) && version.is_none() {
            version = Some("live");
        } else if RE_REMIX_WORD.is_match(word) && version.is_none() {
            version = Some("remix");
        } else if RE_INSTRUMENTAL.is_match(word) && version.is_none() {
            version = Some("instrumental");
        } else {
            facet_tokens.push(word);
        }
    }
    let facet_input = facet_tokens.join(" ");
    let pf = parse_facets(&facet_input);
    // version.is_none(): an explicit version word ("acoustic"/"live"/...)
    // must survive to the plain-query path instead of being swallowed by the
    // compositional facet path.
    if matches!(kind, None | Some("playlist"))
        && version.is_none()
        && pf.residual.is_empty()
        && pf.matched_count >= 2
    {
        let kind = if pf.facets.station_requested {
            Some("station".to_string())
        } else {
            kind.map(str::to_string)
                .or_else(|| Some("playlist".to_string()))
        };
        return PlayIntent {
            ref_str: None,
            query: String::new(),
            kind,
            shuffle,
            version: version.map(str::to_string),
            resume_or_fav: false,
            queries: build_queries(&pf.facets, &facet_input),
            facets: Some(pf.facets),
        };
    }
    if let Some(ref_str) = match_semantic_ref(q) {
        let shuffle = q.split_whitespace().any(|w| RE_SHUFFLE_WORD.is_match(w));
        return PlayIntent {
            ref_str: Some(ref_str),
            query: String::new(),
            kind: None,
            shuffle,
            version: None,
            resume_or_fav: false,
            queries: Vec::new(),
            facets: None,
        };
    }
    let mut kind: Option<&'static str> = None;
    let mut version: Option<&'static str> = None;
    let mut shuffle = false;
    let mut kept: Vec<&str> = Vec::new();
    if RE_LIBRARY_PHRASE.is_match(q) {
        kind = Some("library");
    }
    for word in q.split_whitespace() {
        if RE_SHUFFLE_WORD.is_match(word) {
            shuffle = true;
        } else if RE_MY_WORD.is_match(word) {
            if kind.is_none() {
                kind = Some("library");
            }
        } else if RE_LIBRARY_WORD.is_match(word) {
            if kind.is_none() {
                kind = Some("library");
            }
            kept.push(word);
        } else if RE_ALBUM_WORD.is_match(word) {
            if kind.is_none() {
                kind = Some("album");
            }
        } else if RE_PLAYLIST_WORD.is_match(word) {
            if kind.is_none() {
                kind = Some("playlist");
            }
        } else if RE_ARTIST_WORD.is_match(word) {
            if kind.is_none() {
                kind = Some("artist");
            }
        } else if RE_SONG_WORD.is_match(word) {
            if kind.is_none() {
                kind = Some("song");
            }
        } else if RE_VERSION_FILLER.is_match(word) {
            // Skip filler word "версию/version".
        } else if RE_ACOUSTIC.is_match(word) {
            if version.is_none() {
                version = Some("acoustic");
            }
        } else if RE_LIVE_WORD.is_match(word) {
            if version.is_none() {
                version = Some("live");
            }
        } else if RE_REMIX_WORD.is_match(word) {
            if version.is_none() {
                version = Some("remix");
            }
        } else if RE_INSTRUMENTAL.is_match(word) {
            if version.is_none() {
                version = Some("instrumental");
            }
        } else if RE_MUSIC_FILLER.is_match(word) {
            // Skip generic "музыка/music".
        } else {
            kept.push(word);
        }
    }
    let query = kept.join(" ");
    let resume_or_fav = query.is_empty();
    PlayIntent {
        ref_str: None,
        query,
        kind: kind.map(str::to_string),
        shuffle,
        version: version.map(str::to_string),
        resume_or_fav,
        queries: Vec::new(),
        facets: None,
    }
}

/// Returns `Some` when the text is a play command for Apple Music.
fn parse_play_query(text: &str) -> Option<PlayIntent> {
    let norm = normalize(text);
    if norm.is_empty() {
        return None;
    }
    if RE_VAGUE.is_match(&norm) {
        return None;
    }
    let q: String = if let Some(caps) = RE_EN_PLAY_LEAD.captures(&norm) {
        caps[1].to_string()
    } else if let Some(caps) = RE_EN_PLAY_TRAIL.captures(&norm) {
        caps[1].to_string()
    } else if let Some(caps) = RE_PT_PLAY_LEAD.captures(&norm) {
        caps[1].to_string()
    } else if let Some(caps) = RE_PT_PLAY_TRAIL.captures(&norm) {
        caps[1].to_string()
    } else if RE_MARKER.is_match(&norm)
        && RE_VERB.is_match(&norm)
        && let Some(ref_str) = named_radio_station_ref(&norm)
    {
        let shuffle = norm.split_whitespace().any(|w| RE_SHUFFLE_WORD.is_match(w));
        return Some(PlayIntent {
            ref_str: Some(ref_str),
            query: String::new(),
            kind: None,
            shuffle,
            version: None,
            resume_or_fav: false,
            queries: Vec::new(),
            facets: None,
        });
    } else if RE_MARKER.is_match(&norm) && RE_VERB.is_match(&norm) {
        let stripped = RE_VERB.replace(&norm, "");
        let stripped = RE_MARKER.replace_all(&stripped, " ");
        stripped.split_whitespace().collect::<Vec<_>>().join(" ")
    } else if RE_EN_BARE.is_match(&norm) || RE_PT_BARE.is_match(&norm) {
        return Some(PlayIntent {
            ref_str: None,
            query: String::new(),
            kind: None,
            shuffle: false,
            version: None,
            resume_or_fav: true,
            queries: Vec::new(),
            facets: None,
        });
    } else {
        return None;
    };
    Some(build_intent(&q))
}

// ---------------------------------------------------- control parsing

fn seek_delta(norm: &str) -> Option<f64> {
    if !RE_SEEK_VERB.is_match(norm) {
        return None;
    }
    let negative = norm.contains("назад")
        || (norm.contains("отмота") && !norm.contains("вперед"))
        || norm.contains("rewind");
    let sign = if negative { -1.0 } else { 1.0 };
    let mut total = 0.0;
    let mut found = false;
    for caps in RE_SEEK_NUM.captures_iter(norm) {
        let Some(num) = caps.get(1) else { continue };
        let Ok(value) = num.as_str().parse::<f64>() else {
            continue;
        };
        let unit = caps.get(2).map_or("", |m| m.as_str());
        let mult = if unit.starts_with("мин") || unit.starts_with("min") {
            60.0
        } else if unit.starts_with("час") || unit == "ч" || unit.starts_with("hour") {
            3600.0
        } else {
            1.0
        };
        total += value * mult;
        found = true;
    }
    if found && total > 0.0 {
        return Some((sign * total).clamp(-3600.0, 3600.0));
    }
    if RE_SEEK_HALF.is_match(norm) || RE_SEEK_HALF_EN.is_match(norm) {
        return Some(sign * 30.0);
    }
    if RE_SEEK_PAIR.is_match(norm) {
        return Some(sign * 120.0);
    }
    if RE_SEEK_MIN.is_match(norm) || RE_SEEK_MIN_EN.is_match(norm) {
        return Some(sign * 60.0);
    }
    if RE_SEEK_SEC.is_match(norm) || RE_SEEK_SEC_EN.is_match(norm) {
        return Some(sign * 1.0);
    }
    Some(sign * 30.0)
}

fn sleep_timer_minutes(norm: &str) -> Option<u32> {
    if RE_SLEEP_CANCEL.is_match(norm) {
        return Some(0);
    }
    if let Some(caps) = RE_SLEEP_MIN.captures(norm)
        && let Some(num) = caps.get(1)
    {
        let Ok(value) = num.as_str().parse::<u32>() else {
            return None;
        };
        let mult = caps
            .get(2)
            .is_some_and(|u| u.as_str().starts_with("час") || u.as_str().trim() == "ч");
        return Some(
            (if mult {
                value.saturating_mul(60)
            } else {
                value
            })
            .min(1440),
        );
    }
    if let Some(caps) = RE_SLEEP_OFF.captures(norm)
        && let Some(num) = caps.get(1)
    {
        let Ok(value) = num.as_str().parse::<u32>() else {
            return None;
        };
        let unit = caps.get(2).map_or("", |m| m.as_str().trim());
        let minutes = if unit.starts_with("час") || unit == "ч" {
            value.saturating_mul(60)
        } else if unit.starts_with("сек") {
            value.div_ceil(60).max(1)
        } else {
            value
        };
        return Some(minutes.min(1440));
    }
    if RE_SLEEP_HALF.is_match(norm) {
        return Some(30);
    }
    if RE_SLEEP_HOUR.is_match(norm) {
        return Some(60);
    }
    if let Some(caps) = RE_SLEEP_EN_SET.captures(norm)
        && let Some(num) = caps.get(1)
    {
        let Ok(value) = num.as_str().parse::<u32>() else {
            return None;
        };
        let mult = caps.get(2).is_some_and(|u| u.as_str().starts_with("hour"));
        return Some(
            (if mult {
                value.saturating_mul(60)
            } else {
                value
            })
            .min(1440),
        );
    }
    if let Some(caps) = RE_SLEEP_EN_OFF.captures(norm)
        && let Some(num) = caps.get(1)
    {
        let Ok(value) = num.as_str().parse::<u32>() else {
            return None;
        };
        let unit = caps.get(2).map_or("", |m| m.as_str());
        let minutes = if unit.starts_with("hour") {
            value.saturating_mul(60)
        } else if unit.starts_with("second") {
            value.div_ceil(60).max(1)
        } else {
            value
        };
        return Some(minutes.min(1440));
    }
    None
}

fn minutes_word_ru(n: u32) -> &'static str {
    let n10 = n % 10;
    let n100 = n % 100;
    if n10 == 1 && n100 != 11 {
        "минуту"
    } else if (2..=4).contains(&n10) && !(12..=14).contains(&n100) {
        "минуты"
    } else {
        "минут"
    }
}

/// Returns `Some` when the text is a player control command.
fn parse_control_command(text: &str) -> Option<VoiceControl> {
    let norm = normalize(text);
    if norm.is_empty() {
        return None;
    }
    if let Some(minutes) = sleep_timer_minutes(&norm) {
        return Some(VoiceControl::SleepTimer(minutes));
    }
    if RE_STATE.is_match(&norm) {
        return Some(VoiceControl::State);
    }
    if RE_SHUFFLE_OFF.is_match(&norm) {
        return Some(VoiceControl::ShuffleOff);
    }
    if RE_SHUFFLE_ON.is_match(&norm) {
        return Some(VoiceControl::ShuffleOn);
    }
    if RE_REPEAT_NONE.is_match(&norm) {
        return Some(VoiceControl::RepeatNone);
    }
    if RE_REPEAT_ALL.is_match(&norm) {
        return Some(VoiceControl::RepeatAll);
    }
    if RE_REPEAT_ONE.is_match(&norm) {
        return Some(VoiceControl::RepeatOne);
    }
    if RE_SEEK_START.is_match(&norm) {
        return Some(VoiceControl::SeekStart);
    }
    if let Some(delta) = seek_delta(&norm) {
        return Some(VoiceControl::SeekDelta(delta));
    }
    if RE_PLAYLIST_ADD.captures(&norm).is_some()
        && let Some(caps) = RE_PLAYLIST_ADD.captures(&norm)
    {
        let name = caps
            .get(1)
            .or_else(|| caps.get(2))
            .map_or(String::new(), |m| m.as_str().trim().to_string());
        if !name.is_empty() {
            return Some(VoiceControl::PlaylistAdd(name));
        }
    }
    if RE_LIBRARY_ADD.is_match(&norm) {
        return Some(VoiceControl::LibraryAdd);
    }
    if RE_QUEUE_READ.is_match(&norm) {
        return Some(VoiceControl::Queue);
    }
    if RE_DISLIKE.is_match(&norm) {
        return Some(VoiceControl::Dislike);
    }
    if RE_LOVE.is_match(&norm) {
        return Some(VoiceControl::Love);
    }
    if RE_NEXT.is_match(&norm) {
        return Some(VoiceControl::Next);
    }
    if RE_PREV.is_match(&norm) {
        return Some(VoiceControl::Prev);
    }
    if RE_RESTART.is_match(&norm) {
        return Some(VoiceControl::Restart);
    }
    if RE_PAUSE.is_match(&norm) {
        return Some(VoiceControl::Pause);
    }
    if RE_STOP.is_match(&norm) {
        return Some(VoiceControl::Stop);
    }
    if RE_RESUME.is_match(&norm) {
        return Some(VoiceControl::Resume);
    }
    None
}

// ------------------------------------------------------------ handler

/// Handles `POST /v1/voice`: routes play commands to
/// [`MusicKitService::play`], control commands to
/// [`MusicKitService::control`], and lets everything else pass through
/// untouched (`handled: false`).
pub async fn handle_voice(service: &MusicKitService, req: VoiceRequest) -> VoiceResponse {
    let lang = detect_lang(&req.text, req.lang.as_deref());
    if let Some(intent) = parse_play_query(&req.text) {
        if req.dry_run {
            return VoiceResponse {
                handled: true,
                active: true,
                ..Default::default()
            };
        }
        return play_intent_response(service, &intent, lang, req.active).await;
    }
    let active = req.active || service.snapshot_state().active;
    if !active {
        return VoiceResponse {
            handled: false,
            ..Default::default()
        };
    }
    match parse_control_command(&req.text) {
        Some(_ctrl) if req.dry_run => VoiceResponse {
            handled: true,
            active,
            ..Default::default()
        },
        Some(ctrl) => control_intent_response(service, &ctrl, lang, active).await,
        None => VoiceResponse {
            handled: false,
            ..Default::default()
        },
    }
}

async fn play_intent_response(
    service: &MusicKitService,
    intent: &PlayIntent,
    lang: Lang,
    req_active: bool,
) -> VoiceResponse {
    let play_req = PlayRequest {
        ref_str: intent.ref_str.clone(),
        query: (!intent.query.is_empty()).then(|| intent.query.clone()),
        kind: intent.kind.clone(),
        shuffle: intent.shuffle,
        version: intent.version.clone(),
        resume_or_fav: intent.resume_or_fav,
        url: None,
        id: None,
        queries: intent.queries.clone(),
        facets: intent.facets.clone(),
    };
    match service.play(play_req).await {
        Ok(resp) => {
            let label = resp
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    resp.label
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| (!intent.query.is_empty()).then_some(intent.query.as_str()))
                .map(str::to_string)
                .unwrap_or_else(|| "Apple Music".to_string());
            let cut = resp.cut_seq;
            VoiceResponse {
                handled: true,
                active: true,
                speech: Some(say(
                    lang,
                    &format!("Включаю {label}."),
                    &format!("Playing {label}."),
                )),
                speak: true,
                audio: Some(VoiceAudio {
                    url: resp.stream_url,
                    live: true,
                    title: label,
                    stream_id: Some(format!("tonearm-{cut}")),
                }),
                stop: false,
                suppress_listening: true,
            }
        }
        Err(TonearmError::NotAuthorized) => speech_response(
            req_active,
            lang,
            &say(
                lang,
                "Нужна повторная авторизация в Apple Music на сервере.",
                "Apple Music needs re-authorization on the server.",
            ),
        ),
        Err(TonearmError::NotFound) => {
            let text = if intent.query.is_empty() {
                say(
                    lang,
                    "Ничего не нашла в Apple Music.",
                    "Found nothing in Apple Music.",
                )
            } else {
                let q = &intent.query;
                say(
                    lang,
                    &format!("Не нашла {q} в Apple Music."),
                    &format!("Couldn't find {q} in Apple Music."),
                )
            };
            speech_response(req_active, lang, &text)
        }
        Err(TonearmError::PreviewOnly(_)) => speech_response(
            req_active,
            lang,
            &say(
                lang,
                "Трек доступен только в превью, оформи полную подписку.",
                "This track is preview only; get the full subscription to play it.",
            ),
        ),
        Err(TonearmError::StorefrontMismatch(_)) => speech_response(
            req_active,
            lang,
            &say(
                lang,
                "Трек недоступен в этом регионе.",
                "This track is not available in your region.",
            ),
        ),
        Err(TonearmError::PlaybackFailed(_)) => speech_response(
            req_active,
            lang,
            &say(
                lang,
                "Не удалось воспроизвести трек.",
                "Couldn't play the track.",
            ),
        ),
        Err(_) => speech_response(
            req_active,
            lang,
            &say(
                lang,
                "Не удалось включить Apple Music.",
                "Couldn't start Apple Music.",
            ),
        ),
    }
}

fn stream_url_with_cut(service: &MusicKitService, snap: &HubState) -> String {
    service.stream_url_at(snap.cut_seq)
}

async fn control_intent_response(
    service: &MusicKitService,
    ctrl: &VoiceControl,
    lang: Lang,
    active: bool,
) -> VoiceResponse {
    match ctrl {
        VoiceControl::Pause | VoiceControl::Stop => {
            let action = if matches!(ctrl, VoiceControl::Stop) {
                "stop"
            } else {
                "pause"
            };
            let creq = ControlRequest {
                action: action.to_string(),
                ..Default::default()
            };
            let _ = service.control(creq).await;
            VoiceResponse {
                handled: true,
                active: action != "stop",
                stop: true,
                suppress_listening: true,
                ..Default::default()
            }
        }
        VoiceControl::Next
        | VoiceControl::Prev
        | VoiceControl::Restart
        | VoiceControl::Resume
        | VoiceControl::SeekStart
        | VoiceControl::SeekDelta(_) => {
            let mut creq = ControlRequest {
                action: control_action(ctrl).to_string(),
                ..Default::default()
            };
            if let VoiceControl::SeekDelta(delta) = ctrl {
                creq.delta = Some(*delta);
            }
            match service.control(creq).await {
                Ok(_) => {
                    let snap = service.snapshot_state();
                    let url = stream_url_with_cut(service, &snap);
                    let title = snap
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            snap.label
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        })
                        .map(str::to_string)
                        .unwrap_or_else(|| "Apple Music".to_string());
                    let cut = snap.cut_seq;
                    VoiceResponse {
                        handled: true,
                        active: true,
                        speak: false,
                        audio: Some(VoiceAudio {
                            url,
                            live: true,
                            title,
                            stream_id: Some(format!("tonearm-{cut}")),
                        }),
                        ..Default::default()
                    }
                }
                Err(_) => speech_response(
                    active,
                    lang,
                    &say(
                        lang,
                        "Не удалось выполнить команду в Apple Music.",
                        "Couldn't run that command in Apple Music.",
                    ),
                ),
            }
        }
        VoiceControl::LibraryAdd => match service.library_add(None).await {
            Ok(_) => speech_response(
                active,
                lang,
                &say(
                    lang,
                    "Добавила трек в медиатеку.",
                    "Added the track to your library.",
                ),
            ),
            Err(_) => speech_response(
                active,
                lang,
                &say(
                    lang,
                    "Не удалось добавить трек в медиатеку.",
                    "Couldn't add the track to your library.",
                ),
            ),
        },
        VoiceControl::PlaylistAdd(name) => {
            let result = service.playlist_add(name.clone(), None).await;
            let text = match result {
                Ok(_) => say(
                    lang,
                    &format!("Добавила трек в плейлист {name}."),
                    &format!("Added the track to playlist {name}."),
                ),
                Err(_) => say(
                    lang,
                    &format!("Не удалось добавить трек в плейлист {name}."),
                    &format!("Couldn't add the track to playlist {name}."),
                ),
            };
            speech_response(active, lang, &text)
        }
        VoiceControl::Queue => match service.queue(3).await {
            Ok(value) => speech_response(active, lang, &queue_speech(&value, lang)),
            Err(_) => speech_response(
                active,
                lang,
                &say(
                    lang,
                    "Не удалось прочитать очередь.",
                    "Couldn't read the queue.",
                ),
            ),
        },
        VoiceControl::Love
        | VoiceControl::Dislike
        | VoiceControl::ShuffleOn
        | VoiceControl::ShuffleOff
        | VoiceControl::RepeatOne
        | VoiceControl::RepeatAll
        | VoiceControl::RepeatNone
        | VoiceControl::State
        | VoiceControl::SleepTimer(_) => control_speech_response(service, ctrl, lang, active).await,
    }
}

async fn control_speech_response(
    service: &MusicKitService,
    ctrl: &VoiceControl,
    lang: Lang,
    active: bool,
) -> VoiceResponse {
    let mut creq = ControlRequest {
        action: control_action(ctrl).to_string(),
        ..Default::default()
    };
    match ctrl {
        VoiceControl::ShuffleOn => creq.value = Some("on".to_string()),
        VoiceControl::ShuffleOff => creq.value = Some("off".to_string()),
        VoiceControl::RepeatOne => creq.value = Some("one".to_string()),
        VoiceControl::RepeatAll => creq.value = Some("all".to_string()),
        VoiceControl::RepeatNone => creq.value = Some("none".to_string()),
        VoiceControl::SleepTimer(minutes) => creq.minutes = Some(*minutes),
        _ => {}
    }
    let result = service.control(creq).await;
    let text = match (ctrl, result) {
        (_, Err(_)) => say(
            lang,
            "Не удалось выполнить команду в Apple Music.",
            "Couldn't run that command in Apple Music.",
        ),
        (VoiceControl::Love, _) => say(lang, "Поставила лайк.", "Loved it."),
        (VoiceControl::Dislike, _) => say(lang, "Учла, переключаю.", "Noted, switching."),
        (VoiceControl::ShuffleOn, _) => say(lang, "Включила перемешивание.", "Shuffle on."),
        (VoiceControl::ShuffleOff, _) => say(lang, "Выключила перемешивание.", "Shuffle off."),
        (VoiceControl::RepeatOne, _) => {
            say(lang, "Повторяю текущий трек.", "Repeating this track.")
        }
        (VoiceControl::RepeatAll, _) => say(lang, "Повторяю все.", "Repeating everything."),
        (VoiceControl::RepeatNone, _) => say(lang, "Повтор выключен.", "Repeat off."),
        (VoiceControl::State, _) => state_speech(service, lang),
        (VoiceControl::SleepTimer(0), _) => {
            say(lang, "Таймер сна отменен.", "Sleep timer canceled.")
        }
        (VoiceControl::SleepTimer(n), _) => {
            let word = if lang == Lang::Ru {
                minutes_word_ru(*n)
            } else if *n == 1 {
                "minute"
            } else {
                "minutes"
            };
            say(
                lang,
                &format!("Таймер сна на {n} {word}."),
                &format!("Sleep timer set for {n} {word}."),
            )
        }
        _ => String::new(),
    };
    speech_response(active, lang, &text)
}

fn state_speech(service: &MusicKitService, lang: Lang) -> String {
    let snap = service.snapshot_state();
    let track = snap
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            snap.label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string);
    let artist = snap
        .artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (track, artist) {
        (Some(t), Some(a)) if !t.contains(a) => say(
            lang,
            &format!("Сейчас играет {t}, {a}."),
            &format!("Now playing {t}, {a}."),
        ),
        (Some(t), _) => say(
            lang,
            &format!("Сейчас играет {t}."),
            &format!("Now playing {t}."),
        ),
        (None, _) => say(lang, "Сейчас ничего не играет.", "Nothing is playing."),
    }
}

fn queue_speech(value: &Value, lang: Lang) -> String {
    let arr = value
        .get("upcoming")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    let Some(arr) = arr else {
        return say(
            lang,
            "Дальше в очереди ничего нет.",
            "Nothing next in the queue.",
        );
    };
    let mut items: Vec<String> = Vec::new();
    for item in arr {
        let Some(title) = item
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let artist = item
            .get("artist")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        items.push(match artist {
            Some(a) => format!("{title}, {a}"),
            None => title.to_string(),
        });
    }
    if items.is_empty() {
        return say(
            lang,
            "Дальше в очереди ничего нет.",
            "Nothing next in the queue.",
        );
    }
    let joined = items.join(", ");
    say(
        lang,
        &format!("Дальше в очереди: {joined}."),
        &format!("Next in the queue: {joined}."),
    )
}

fn speech_response(active: bool, _lang: Lang, text: &str) -> VoiceResponse {
    VoiceResponse {
        handled: true,
        active,
        speak: true,
        suppress_listening: true,
        speech: Some(text.to_string()),
        ..Default::default()
    }
}

// --------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(text: &str) -> PlayIntent {
        parse_play_query(text).expect("play intent")
    }

    fn ctrl(text: &str) -> VoiceControl {
        parse_control_command(text).expect("control command")
    }

    #[test]
    fn play_ru_basic_query() {
        let i = intent("включи bohemian rhapsody на эпл мьюзик");
        assert_eq!(i.query, "bohemian rhapsody");
        assert_eq!(i.kind, None);
        assert!(!i.resume_or_fav);
    }

    #[test]
    fn play_ru_album_kind() {
        let i = intent("поставь альбом темная сторона луны на эпл мьюзик");
        assert_eq!(i.kind.as_deref(), Some("album"));
        assert_eq!(i.query, "темная сторона луны");
    }

    #[test]
    fn play_ru_shuffle_flag() {
        let i = intent("включи песню hey jude вперемешку на эпл мьюзик");
        assert!(i.shuffle);
        assert_eq!(i.query, "hey jude");
    }

    #[test]
    fn play_semantic_ref_mix() {
        let i = intent("включи микс избранного на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("mix:essentials"));
        assert!(!i.resume_or_fav);
    }

    #[test]
    fn play_semantic_ref_replay_year() {
        let i = intent("включи реплей за 2024 на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("replay:2024"));
    }

    #[test]
    fn play_semantic_ref_replay_all_time() {
        let i = intent("включи реплей за все время на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("replay:all-time"));
    }

    #[test]
    fn play_semantic_ref_station_artist() {
        let i = intent("включи станцию radiohead на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("station:artist:radiohead"));
    }

    #[test]
    fn play_semantic_ref_station_genre_ru() {
        let i = intent("включи радио джаз на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("station:genre:jazz"));
        let i = intent("включи радио рок на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("station:genre:rock"));
        let i = intent("включи радио лоуфай на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("station:genre:lo-fi"));
    }

    #[test]
    fn play_semantic_ref_station_genre_music_filler_stripped() {
        let i = intent("поставь станцию классическая музыка на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("station:genre:classical"));
        let i = intent("включи радио electronic music на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("station:genre:electronic"));
    }

    #[test]
    fn play_semantic_ref_station_artist_explicit_prefix_overrides_genre() {
        let i = intent("включи радио группы джаз на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("station:artist:джаз"));
        let i = intent("включи радио артист metallica на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("station:artist:metallica"));
    }

    fn station_ref(text: &str) -> Option<String> {
        match_semantic_ref(&normalize(text))
    }

    #[test]
    fn play_semantic_ref_station_genre_inflected_forms() {
        assert_eq!(
            station_ref("станцию классической музыки").as_deref(),
            Some("station:genre:classical")
        );
        assert_eq!(
            station_ref("радио электронной музыки").as_deref(),
            Some("station:genre:electronic")
        );
        assert_eq!(
            station_ref("радио альтернативной музыки").as_deref(),
            Some("station:genre:alternative")
        );
        assert_eq!(
            station_ref("радио по джазу").as_deref(),
            Some("station:genre:jazz")
        );
        assert_eq!(
            station_ref("радио джаза").as_deref(),
            Some("station:genre:jazz")
        );
        assert_eq!(
            station_ref("станция рока").as_deref(),
            Some("station:genre:rock")
        );
        assert_eq!(
            station_ref("радио метал").as_deref(),
            Some("station:genre:metal")
        );
        assert_eq!(
            station_ref("радио электроника").as_deref(),
            Some("station:genre:electronic")
        );
        assert_eq!(
            station_ref("радио lofi").as_deref(),
            Some("station:genre:lo-fi")
        );
        assert_eq!(
            station_ref("радио хеви метал").as_deref(),
            Some("station:genre:heavy metal")
        );
        assert_eq!(
            station_ref("радио классический рок").as_deref(),
            Some("station:genre:classic rock")
        );
        assert_eq!(
            station_ref("радио латино").as_deref(),
            Some("station:genre:latin")
        );
        assert_eq!(
            station_ref("станцию в жанре джаз").as_deref(),
            Some("station:genre:jazz")
        );
    }

    #[test]
    fn play_semantic_ref_station_artist_overrides_and_noncollision() {
        assert_eq!(
            station_ref("радио исполнителя джаз").as_deref(),
            Some("station:artist:джаз")
        );
        assert_eq!(
            station_ref("радио по группе кино").as_deref(),
            Some("station:artist:кино")
        );
        assert_eq!(
            station_ref("радио kid rock").as_deref(),
            Some("station:artist:kid rock")
        );
    }

    #[test]
    fn genre_station_map_keys_are_normalized_and_unique() {
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for (key, _genre) in GENRE_STATION_MAP {
            assert!(
                seen.insert(*key),
                "duplicate key in GENRE_STATION_MAP: {key:?}"
            );
            assert_eq!(normalize(key), *key, "un-normalized key: {key:?}");
        }
    }

    #[test]
    fn genre_station_map_extended_genres() {
        assert_eq!(
            station_ref("радио даб").as_deref(),
            Some("station:genre:dub")
        );
        assert_eq!(
            station_ref("радио даб техно").as_deref(),
            Some("station:genre:dub techno")
        );
        assert_eq!(
            station_ref("радио дабстеп").as_deref(),
            Some("station:genre:dubstep")
        );
        assert_eq!(
            station_ref("радио танцевальная музыка").as_deref(),
            Some("station:genre:dance")
        );
        assert_eq!(
            station_ref("радио dance").as_deref(),
            Some("station:genre:dance")
        );
        assert_eq!(
            station_ref("станцию пост панк").as_deref(),
            Some("station:genre:post-punk")
        );
        assert_eq!(
            station_ref("радио 80х").as_deref(),
            Some("station:genre:80s")
        );
        assert_eq!(
            station_ref("радио русский рок").as_deref(),
            Some("station:genre:russian rock")
        );
    }

    #[test]
    fn play_semantic_ref_mood() {
        let i = intent("включи музыку для спорта на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("mood:workout"));
    }

    #[test]
    fn play_vague_rejected() {
        assert!(parse_play_query("включи что нибудь на эпл мьюзик").is_none());
        assert!(parse_play_query("подбери музыку на эпл мьюзик").is_none());
        assert!(parse_play_query("посоветуй музыку на эпл мьюзик").is_none());
    }

    #[test]
    fn play_requires_marker() {
        assert!(parse_play_query("включи музыку").is_none());
        assert!(parse_play_query("включи bohemian rhapsody").is_none());
    }

    #[test]
    fn play_en_basic() {
        let i = intent("play bohemian rhapsody on apple music");
        assert_eq!(i.query, "bohemian rhapsody");
        let i = intent("apple music play chill mix");
        assert_eq!(i.ref_str.as_deref(), Some("mix:chill"));
    }

    #[test]
    fn play_en_bare_resume() {
        let i = intent("play apple music");
        assert!(i.resume_or_fav);
    }

    #[test]
    fn play_en_vague_rejected() {
        assert!(parse_play_query("play something on apple music").is_none());
        assert!(parse_play_query("play anything on apple music").is_none());
    }

    #[test]
    fn play_ru_resume_or_fav() {
        let i = intent("включи эпл мьюзик");
        assert!(i.resume_or_fav);
    }

    #[test]
    fn play_version_acoustic() {
        let i = intent("поставь hey jude acoustic на эпл мьюзик");
        assert_eq!(i.version.as_deref(), Some("acoustic"));
        assert_eq!(i.query, "hey jude");
    }

    #[test]
    fn control_next_prev() {
        assert_eq!(ctrl("следующий трек"), VoiceControl::Next);
        assert_eq!(ctrl("пропусти"), VoiceControl::Next);
        assert_eq!(ctrl("skip"), VoiceControl::Next);
        assert_eq!(ctrl("предыдущий трек"), VoiceControl::Prev);
        assert_eq!(ctrl("назад"), VoiceControl::Prev);
    }

    #[test]
    fn control_pause_stop_resume() {
        assert_eq!(ctrl("пауза"), VoiceControl::Pause);
        assert_eq!(ctrl("поставь на паузу"), VoiceControl::Pause);
        assert_eq!(ctrl("стоп"), VoiceControl::Stop);
        assert_eq!(ctrl("выключи музыку"), VoiceControl::Stop);
        assert_eq!(ctrl("продолжи"), VoiceControl::Resume);
        assert_eq!(ctrl("play"), VoiceControl::Resume);
    }

    #[test]
    fn control_state() {
        assert_eq!(ctrl("что играет"), VoiceControl::State);
        assert_eq!(ctrl("что сейчас играет"), VoiceControl::State);
        assert_eq!(ctrl("what is playing"), VoiceControl::State);
    }

    #[test]
    fn control_shuffle() {
        assert_eq!(ctrl("перемешай"), VoiceControl::ShuffleOn);
        assert_eq!(ctrl("выключи перемешивание"), VoiceControl::ShuffleOff);
        assert_eq!(ctrl("shuffle off"), VoiceControl::ShuffleOff);
    }

    #[test]

    fn control_repeat() {
        assert_eq!(ctrl("повтор трека"), VoiceControl::RepeatOne);
        assert_eq!(ctrl("повтор плейлиста"), VoiceControl::RepeatAll);
        assert_eq!(ctrl("выключи повтор"), VoiceControl::RepeatNone);
    }

    #[test]
    fn control_seek_start_restart() {
        assert_eq!(ctrl("перемотай в начало"), VoiceControl::SeekStart);
        assert_eq!(ctrl("сначала"), VoiceControl::Restart);
    }

    #[test]
    fn control_seek_delta_ru() {
        assert_eq!(
            ctrl("перемотай на 30 секунд"),
            VoiceControl::SeekDelta(30.0)
        );
        assert_eq!(
            ctrl("отмотай назад 2 минуты"),
            VoiceControl::SeekDelta(-120.0)
        );
        assert_eq!(
            ctrl("перемотай вперед на минуту"),
            VoiceControl::SeekDelta(60.0)
        );
    }

    #[test]
    fn control_seek_delta_en() {
        assert_eq!(
            ctrl("fast forward 30 seconds"),
            VoiceControl::SeekDelta(30.0)
        );
        assert_eq!(ctrl("rewind 30 seconds"), VoiceControl::SeekDelta(-30.0));
    }

    #[test]
    fn control_sleep_timer() {
        assert_eq!(ctrl("таймер сна на 30 минут"), VoiceControl::SleepTimer(30));
        assert_eq!(ctrl("отмени таймер сна"), VoiceControl::SleepTimer(0));
        assert_eq!(
            ctrl("выключи музыку через час"),
            VoiceControl::SleepTimer(60)
        );
        assert_eq!(ctrl("таймер сна на полчаса"), VoiceControl::SleepTimer(30));
        assert_eq!(
            ctrl("sleep timer for 45 minutes"),
            VoiceControl::SleepTimer(45)
        );
        assert_eq!(ctrl("cancel sleep timer"), VoiceControl::SleepTimer(0));
    }

    #[test]
    fn control_library_playlist_queue() {
        assert_eq!(ctrl("добавь трек в медиатеку"), VoiceControl::LibraryAdd);
        assert_eq!(
            ctrl("добавь трек в плейлист вечеринка"),
            VoiceControl::PlaylistAdd("вечеринка".to_string())
        );
        assert_eq!(ctrl("что дальше в очереди"), VoiceControl::Queue);
        assert_eq!(
            ctrl("add this track to playlist evening"),
            VoiceControl::PlaylistAdd("evening".to_string())
        );
    }

    #[test]
    fn control_love_dislike() {
        assert_eq!(ctrl("поставь лайк"), VoiceControl::Love);
        assert_eq!(ctrl("дизлайк"), VoiceControl::Dislike);
    }

    #[test]
    fn normalize_basics() {
        assert_eq!(
            normalize("Алиса, поставь музыку на эпл мьюзик"),
            "поставь музыку на эпл мьюзик"
        );
        assert_eq!(normalize("включи музыку пожалуйста"), "включи музыку");
        assert_eq!(normalize("Ёлка"), "елка");
        assert_eq!(normalize("что-нибудь"), "что нибудь");
    }

    #[test]
    fn control_does_not_steal_unrelated_speech() {
        assert_eq!(parse_control_command("неделю назад"), None);
        assert_eq!(parse_control_command("мне нравится погода"), None);
        assert_eq!(parse_control_command("что было дальше в фильме"), None);
        assert_eq!(parse_control_command("let's play a game"), None);
        assert_eq!(parse_control_command("don't like it"), None);
    }

    #[test]
    fn normalize_keeps_hyphenated_decades_joined() {
        assert_eq!(normalize("80-х"), "80х");
        assert_eq!(normalize("радио 2000-х"), "радио 2000х");
        assert_eq!(normalize("включи 90-х"), "включи 90х");
    }

    #[test]
    fn play_semantic_ref_hyphenated_decades() {
        assert_eq!(
            station_ref("радио 80-х").as_deref(),
            Some("station:genre:80s")
        );
        assert_eq!(
            station_ref("радио 90-х").as_deref(),
            Some("station:genre:90s")
        );
        assert_eq!(
            station_ref("радио 2000-х").as_deref(),
            Some("station:genre:2000s")
        );
        assert_eq!(
            station_ref("радио 70-х").as_deref(),
            Some("station:genre:70s")
        );
        assert_eq!(
            station_ref("радио 60-х").as_deref(),
            Some("station:genre:60s")
        );
        assert_eq!(
            station_ref("радио 50-х").as_deref(),
            Some("station:genre:50s")
        );
        assert_eq!(
            station_ref("радио 00-х").as_deref(),
            Some("station:genre:2000s")
        );
        assert_eq!(
            station_ref("радио 10-х").as_deref(),
            Some("station:genre:2010s")
        );
        assert_eq!(
            station_ref("радио 20-х").as_deref(),
            Some("station:genre:2020s")
        );
    }

    #[test]
    fn play_question_without_verb_is_not_playback() {
        assert!(parse_play_query("что такое apple music 1").is_none());
        assert!(parse_play_query("что такое apple music hits").is_none());
    }

    #[test]
    fn play_named_apple_music_radio_stations() {
        let i = intent("включи apple music 1");
        assert_eq!(i.ref_str.as_deref(), Some("radio:apple-music-1"));
        assert!(i.query.is_empty());
        let i = intent("включи apple music hits на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("radio:hits"));
        let i = intent("поставь apple music country");
        assert_eq!(i.ref_str.as_deref(), Some("radio:country"));
        let i = intent("включи apple music club на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("radio:club"));
        let i = intent("включи apple music chill");
        assert_eq!(i.ref_str.as_deref(), Some("radio:chill"));
        let i = intent("включи apple music musica uno");
        assert_eq!(i.ref_str.as_deref(), Some("radio:musica-uno"));
    }

    #[test]
    fn semantic_ref_guarded_substring_collisions() {
        assert_eq!(station_ref("queen essentials"), None);
        assert_eq!(station_ref("essentials").as_deref(), Some("mix:essentials"));
        assert_eq!(station_ref("детская площадка"), None);
        assert_eq!(station_ref("детскую музыку").as_deref(), Some("mood:kids"));
        assert_eq!(station_ref("детская музыка").as_deref(), Some("mood:kids"));
    }

    #[test]
    fn play_compositional_facets_2000s_rock() {
        let i = intent("включи рок нулевых в эпл мьюзик");
        assert_eq!(i.ref_str, None);
        let facets = i.facets.as_ref().expect("facets");
        assert_eq!(facets.genre.as_deref(), Some("rock"));
        assert_eq!(facets.era.as_deref(), Some("2000s"));
        assert!(!facets.station_requested);
        assert_eq!(i.queries.first().map(String::as_str), Some("2000s rock"));
        assert_eq!(i.kind.as_deref(), Some("playlist"));
        assert_eq!(i.query, "");
        assert!(!i.resume_or_fav);
    }

    #[test]
    fn play_compositional_facets_playlist_kind() {
        let i = intent("включи плейлист рок нулевых в эпл мьюзик");
        let facets = i.facets.as_ref().expect("facets");
        assert_eq!(facets.genre.as_deref(), Some("rock"));
        assert_eq!(facets.era.as_deref(), Some("2000s"));
        assert_eq!(i.kind.as_deref(), Some("playlist"));
        assert_eq!(i.ref_str, None);
    }

    #[test]
    fn play_compositional_facets_station_word() {
        let i = intent("включи радио рок нулевых в эпл мьюзик");
        assert_ne!(i.ref_str.as_deref(), Some("station:artist:рок нулевых"));
        let facets = i.facets.as_ref().expect("facets");
        assert_eq!(facets.genre.as_deref(), Some("rock"));
        assert_eq!(facets.era.as_deref(), Some("2000s"));
        assert!(facets.station_requested);
        assert_eq!(i.kind.as_deref(), Some("station"));
        assert_eq!(i.queries.first().map(String::as_str), Some("2000s rock"));
    }

    #[test]
    fn play_compositional_facets_genre_mood() {
        let i = intent("включи инди для бега на apple music");
        let facets = i.facets.as_ref().expect("facets");
        assert_eq!(facets.genre.as_deref(), Some("indie"));
        assert_eq!(facets.mood.as_deref(), Some("running"));
        assert_eq!(i.ref_str, None);
        assert_eq!(i.queries.first().map(String::as_str), Some("indie running"));
    }

    #[test]
    fn play_compositional_facets_region_genre() {
        let i = intent("включи бразильский джаз в эпл мьюзик");
        let facets = i.facets.as_ref().expect("facets");
        assert_eq!(facets.region.as_deref(), Some("brazilian"));
        assert_eq!(facets.genre.as_deref(), Some("jazz"));
        assert_eq!(
            i.queries.first().map(String::as_str),
            Some("brazilian jazz")
        );
        assert_eq!(i.ref_str, None);
    }

    #[test]
    fn play_compositional_facets_non_regression() {
        // Explicit artist prefix still wins over facets.
        let i = intent("включи радио группы рок острова в эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("station:artist:рок острова"));
        assert_eq!(i.facets, None);
        // Unknown words stay a plain query (Residual Guard).
        let i = intent("включи рокот космодрома в эпл мьюзик");
        assert_eq!(i.ref_str, None);
        assert_eq!(i.facets, None);
        assert_eq!(i.query, "рокот космодрома");
        // Single-facet legacy shortcuts are untouched.
        let i = intent("включи радио джаз на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("station:genre:jazz"));
        let i = intent("включи музыку для сна на эпл мьюзик");
        assert_eq!(i.ref_str.as_deref(), Some("mood:sleep"));
    }

    #[test]
    fn lang_detection() {
        assert_eq!(detect_lang("включи музыку", None), Lang::Ru);
        assert_eq!(detect_lang("play music", None), Lang::En);
        assert_eq!(detect_lang("play music", Some("ru")), Lang::Ru);
    }

    #[test]
    fn play_facet_path_skipped_when_version_set() {
        // M8: an explicit version word must survive instead of being
        // swallowed by the compositional facet path.
        let i = intent("включи рок нулевых acoustic на эпл мьюзик");
        assert_eq!(i.facets, None);
        assert_eq!(i.version.as_deref(), Some("acoustic"));
        assert_eq!(i.query, "рок нулевых");
    }

    #[test]
    fn play_facet_path_residual_overwrite_falls_back_to_query() {
        // "инди рок нулевых": the slot overwrite lands in residual, so the
        // facet path is skipped and the phrase stays a plain query.
        let i = intent("включи инди рок нулевых на эпл мьюзик");
        assert_eq!(i.facets, None);
        assert_eq!(i.ref_str, None);
        assert_eq!(i.query, "инди рок нулевых");
    }

    #[test]
    fn play_pt_jazz_sleep() {
        let i = intent("Toque jazz para dormir no Apple Music");
        let facets = i.facets.as_ref().expect("facets");
        assert_eq!(facets.genre.as_deref(), Some("jazz"));
        assert_eq!(facets.mood.as_deref(), Some("sleep"));
        assert_eq!(i.ref_str, None);
    }

    #[test]
    fn play_pt_bare_and_polite() {
        let i = intent("Toque no Apple Music");
        assert!(i.resume_or_fav);
        let i = intent("Reproduza jazz para dormir na Apple Music por favor");
        let facets = i.facets.as_ref().expect("facets");
        assert_eq!(facets.genre.as_deref(), Some("jazz"));
        assert_eq!(facets.mood.as_deref(), Some("sleep"));
    }

    #[test]
    fn play_pt_rock_brazilian_2000s() {
        let i = intent("Toca rock brasileiro anos 2000 na Apple Music");
        let facets = i.facets.as_ref().expect("facets");
        assert_eq!(facets.genre.as_deref(), Some("rock"));
        assert_eq!(facets.region.as_deref(), Some("brazilian"));
        assert_eq!(facets.era.as_deref(), Some("2000s"));
    }

    #[test]
    fn play_pt_baile_funk_2000s() {
        let i = intent("Apple Music toque funk carioca anos 2000");
        let facets = i.facets.as_ref().expect("facets");
        assert_eq!(facets.genre.as_deref(), Some("baile-funk"));
        assert_eq!(facets.era.as_deref(), Some("2000s"));
    }

    #[test]
    fn play_pt_plain_speech_not_handled() {
        // No Apple Music marker -> not a play command, no regression.
        assert!(parse_play_query("Toque jazz para dormir").is_none());
    }
}

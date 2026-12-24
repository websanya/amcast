# tonearm

[Страница проекта](https://websanya.github.io/tonearm/ru/) | [English README](README.md) ([project page](https://websanya.github.io/tonearm/))

Серверный мост Apple Music в HTTP/Icecast-поток и REST/SSE API поверх официального Google Chrome (`--headless=new`), Widevine CDM и MusicKit JS v3. Написан на Rust (`edition = 2024`, `unsafe_code = "forbid"`).

Позволяет воспроизводить свою подписку Apple Music на Snapcast, Home Assistant, Sonos, MPD, Chromecast и умных колонках (например через `quasar-bridge`) с Linux x86_64 сервера без Android-устройства, `.wvd`-ключей и `Xvfb`.

> **Дисклеймер и правила сервиса (ToS)**
> `tonearm` это неофициальный открытый проект для личного некоммерческого использования со своей активной подпиской Apple Music. Проект не связан с Apple Inc. и не одобрен ею. Apple Music товарный знак Apple Inc.
>
> `tonearm` **не** обходит DRM, не извлекает ключи Widevine, не содержит встроенных токенов и не сохраняет аудио на диск. Воспроизведение идет исключительно внутри немодифицированного Google Chrome со штатным Widevine CDM, а звук снимается с виртуального аудиовыхода ОС (PulseAudio/PipeWire null-sink) в реальном времени. Автоматическое (headless) воспроизведение формально не предусмотрено Apple Media Services Terms and Conditions: Apple может в любой момент изменить веб-API, сбросить сессию или ограничить аккаунт. Использование на свой риск.

## Возможности

- Zero-copy MP3 ring-buffer (`/live.mp3`) с чистым стартом трека по метке `cut_seq`, выравниванием по MPEG-фрейму, `Accept-Ranges: none` и RAII-счетчиком активных клиентов.
- Поток `/live.flac` кодирует захваченный 48 кГц 16-бит стерео PCM из PulseAudio sink во FLAC, избегая второго lossy-кодирования (AAC в MP3). Веб-источник MusicKit JS v3 все равно отдает AAC 256 kbps, поэтому это не Apple Music Lossless (ALAC) и не Dolby Atmos.
- Покрытие Apple Music API v1 через канонические `semantic ref`:
  - Еженедельные миксы: `mix:essentials`, `mix:new-music`, `mix:heavy-rotation`, `mix:get-up`, `mix:chill`, `mix:friends`
  - Персональные и алгоритмические станции (`station:personal`, `station:discovery`, `station:artist:<name|id>`, `station:song:<name|id>`, `station:genre:<slug>`)
  - Живое радио Apple Music: `radio:apple-music-1`, `radio:hits`, `radio:country`, `radio:club`, `radio:chill`, `radio:musica-uno`
  - Apple Music Replay: `replay:latest`, `replay:2024`, `replay:all-time`
  - Чарты, история и настроения: `chart:top100:global`, `chart:top100:country`, `chart:city:<name>`, `chart:genre:<name|id>`, `history:recent-tracks`, `history:heavy-rotation`, `history:recently-added`, `mood:workout|focus|sleep|party|road-trip|relax|kids`
  - Прямые ссылки и поиск: `catalog:<type>:<id>`, `library:<type>:<id>`, свободный поиск с `kind`, `shuffle` и версиями (`acoustic`, `live`, `remix`, `instrumental`)
- Управление плеером, очередью и медиатекой (`POST /v1/play`, `POST /v1/control`, `GET/POST /v1/queue`, `PATCH /v1/queue` с `op` `move`, `remove` или `clear` и опциональной проверкой `expectedId` с ответом `409 Conflict` при несовпадении, `DELETE /v1/queue/{index}`, `DELETE /v1/queue`, `POST /v1/rate`, `POST /v1/library/add`, `POST /v1/playlists/add`, `GET /v1/browse/{category}` с 9 статическими категориями `mixes`, `stations`, `radio`, `replay`, `charts`, `history`, `moods`, `playlists`, `genres` и параметрическими `curator:apple-curators:<id>`, `curator:curators:<id>`, `radio-show:<stationId>`, `episodes:<stationId>`, `GET /v1/search` с `browseRef` у curator-результатов, `GET /v1/state`, `GET /v1/events` SSE, `/healthz`, `/readyz`, `/metrics`, `/live.mp3`, `/live.flac`).
- Быстрые голосовые команды (`POST /v1/voice`) со встроенными лексиконами `ru`, `en` и `pt` (`pt-BR`), фолдингом диакритики, переопределением лексиконов через `--lexicon-dir` / `TONEARM_LEXICON_DIR` и pt-BR командами воспроизведения вроде «apple music toca ...» и «toca ... no apple music».
- Watchdog активных клиентов (автопауза через 20с при 0 слушателей и автовозобновление при подключении), ночной мягкий рестарт Chrome в 04:30, остановка дерева процессов через `killpg`, bind по умолчанию на `127.0.0.1`, fail-closed bearer-токен на не-loopback, выделенный read-only `TONEARM_STREAM_TOKEN` для `/live.mp3` и `/live.flac`, защита от DNS-rebinding, права `0700` на профиль Chrome, сохранение тегов storefront и языка в `<profile_dir>/tonearm-session.json` и ответ `503` на `/readyz` при `preview_only`, `not_authorized`, `storefront_unknown` или `storefront_mismatch` с автовосстановлением при полном воспроизведении.

## Ограничения

- Веб-версия MusicKit JS v3 отдает AAC 256 kbps. Поток `/live.mp3` перекодирует этот захват в 320 kbps MP3 для совместимости с плеерами, а `/live.flac` кодирует тот же захваченный 48 кГц 16-бит стерео PCM из PulseAudio sink во FLAC, избегая второго lossy-кодирования (AAC в MP3). Веб-источник остается AAC 256 kbps, поэтому это не Apple Music Lossless (ALAC) и не Dolby Atmos.
- Официальный `google-chrome-stable` с Widevine выпускается только под Linux x86_64.
- Индивидуальная подписка Apple Music допускает 1 активный поток одновременно. При старте воспроизведения на телефоне watchdog замечает внешнюю остановку и закрывает `/live.mp3` и `/live.flac`.
- Лицензия Google Chrome и Widevine запрещает распространять их бинарники в публичных Docker-образах: собирайте образ локально по приложенному `Dockerfile` или запускайте бинарник `tonearm` через `deploy/tonearm.service`.

## Интеграции и другие проекты

- [Home Assistant](docs/integrations/home-assistant.md)
- [Snapcast, MPD, VLC, `mpv` и ESP32](docs/integrations/snapcast-mpd.md)
- [Встроенный MCP-сервер (`/mcp`)](docs/integrations/mcp.md)
- [Яндекс Станция и `quasar-bridge` (`/v1/voice` и `/mcp`)](docs/integrations/quasar-bridge.md)
- Другие проекты автора: [station-suite](https://websanya.github.io/station-suite/ru/), [tg-mtproto-rss](https://websanya.github.io/tg-mtproto-rss/ru/), [все проекты](https://websanya.github.io/ru/).

## Лицензия

Apache-2.0. Подробнее в [LICENSE](LICENSE).

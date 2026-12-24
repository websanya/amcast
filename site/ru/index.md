# tonearm

tonearm запускает официальный MusicKit JS v3 в headless Chrome через CDP, снимает 48 кГц 16-бит стерео PCM с PulseAudio sink и отдает потоки /live.mp3 и /live.flac по HTTP. MP3-поток совместим с Icecast, а нативный HTTP FLAC-поток избегает второго lossy-кодирования (AAC в MP3); веб-источник остается AAC 256 kbps. Дает REST/SSE API с правкой очереди и параметрическим browse, встроенный /mcp для ИИ-агентов и быстрый /v1/voice для умных колонок, Home Assistant, Snapcast, MPD и ESP32.

tonearm не обходит DRM и не переупаковывает Chrome или Widevine. Воспроизведение идет через официальный MusicKit с вашей подпиской, а автоматизация веб-плеера остается неофициальным сценарием только для личного некоммерческого использования. Риск по условиям использования Apple Music на вас, проект не связан с Apple.

## Архитектурные решения

- Headless Chrome + MusicKit JS v3 через CDP. Запускает официальный MusicKit JS v3 в headless Chrome по CDP (флаг --headless=new), без Xvfb и без переупаковки Chrome или Widevine.
- Icecast-совместимый /live.mp3 и нативный HTTP FLAC /live.flac. Снимает 48 кГц 16-бит стерео PCM с PulseAudio sink и отдает /live.mp3 с выравниванием MPEG-кадров и счетчиком cut_seq, а на /live.flac нативный HTTP FLAC-поток под тем же TONEARM_STREAM_TOKEN, избегая второго lossy-кодирования (AAC в MP3). MusicKit JS v3 все равно декодирует AAC 256 kbps.
- Semantic refs, правка очереди и REST API. Цели адресуются semantic refs (mix:*, station:*, radio:*, replay:*, chart:*, history:*, mood:*, catalog:* и library:*) без привязки к языку. PATCH /v1/queue правит очередь с опциональным 409-гардом по expectedId, плюс DELETE /v1/queue очищает очередь. Curator, radio-show и episodes это параметрические browse-категории, а facet-поиск использует встроенные лексиконы RU, EN и PT с переопределением через --lexicon-dir.
- Встроенные /mcp и /v1/voice. Streamable HTTP MCP-сервер (/mcp с queue_move, queue_remove, queue_clear, параметрическим browse и tonearm://now-playing), а также быстрый /v1/voice webhook (~100 мс) с маршрутизацией по жанрам радио и поддержкой команд pt-BR.
- Наблюдаемость. Пробы /healthz и /readyz, метрики Prometheus на /metrics с tonearm_stream_clients{format="mp3"|"flac"} и ночной мягкий перезапуск Chrome. /readyz отдает 503, когда сессия preview-only, не авторизована или указывает на чужой storefront.
- Безопасность fail-closed. Rust edition 2024 с unsafe_code = forbid, раздельные admin Bearer и read-only stream-токен, защита Host/Origin от DNS-rebinding и локальный Dockerfile.

## Сравнение

| Критерий | tonearm | AirPlay | Music Assistant |
|---|---|---|---|
| Headless Linux / без iPhone | Да | Нет, нужен iOS или macOS | Зависит от провайдера |
| Поток для любых плееров | /live.mp3 и /live.flac | Только AirPlay-приемники | Внутренний стек MA |
| Semantic refs и REST/SSE | Да, mix:*, station:*, replay:* | Нет | Внутренний API |
| Качество и задержка | MP3 320 kbps или FLAC из sink PCM (веб AAC 256 kbps), несколько секунд | ALAC/AAC | Зависит от источника |

## Быстрый старт

```bash
docker build -t tonearm .
docker compose up -d

curl -X POST http://127.0.0.1:18102/v1/play \
  -H "Authorization: Bearer $TONEARM_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"ref": "mix:essentials"}'
```

## Частые вопросы

### Законно ли это и обходит ли DRM?

Обхода DRM нет. Воспроизведение идет через официальный MusicKit с вашей подпиской, автоматизация веб-плеера остается неофициальным сценарием только для личного некоммерческого использования. Риск по условиям использования Apple Music на вас, проект не связан с Apple.

### Какое качество звука и задержка?

/live.mp3 отдает MP3 320 kbps, а /live.flac кодирует захваченный 48 кГц 16-бит стерео PCM из PulseAudio sink во FLAC, избегая второго lossy-кодирования (AAC в MP3). Задержка буфера несколько секунд, ALAC и Atmos по-прежнему недоступны, потому что MusicKit JS v3 декодирует AAC 256 kbps.

### Почему нет готового образа в GHCR?

Лицензии Chrome и Widevine запрещают распространение. В репозитории только код tonearm под Apache-2.0 и локальный Dockerfile, образ вы собираете сами.

### Можно ли выставить в интернет и скачивать треки?

Нет. Только LAN или VPN, один аккаунт и один поток. Это не загрузчик и не риппер, а мост воспроизведения.

Source: https://github.com/websanya/tonearm

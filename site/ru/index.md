# tonearm

tonearm запускает официальный MusicKit JS v3 в headless Chrome через CDP, отдает выровненный живой MP3-поток по HTTP/Icecast (/live.mp3) и дает REST/SSE API, встроенный /mcp для ИИ-агентов и быстрый /v1/voice для умных колонок, Home Assistant, Snapcast, MPD и ESP32.

tonearm не обходит DRM и не переупаковывает Chrome или Widevine. Воспроизведение идет через официальный MusicKit с вашей подпиской, а автоматизация веб-плеера остается неофициальным сценарием только для личного некоммерческого использования. Риск по условиям использования Apple Music на вас, проект не связан с Apple.

## Архитектурные решения

- Headless Chrome + MusicKit JS v3 через CDP. Запускает официальный MusicKit JS v3 в headless Chrome по CDP (флаг --headless=new), без Xvfb и без переупаковки Chrome или Widevine.
- Icecast-совместимый /live.mp3. Отдает живой MP3 по адресу /live.mp3 с выравниванием MPEG-кадров, счетчиком cut_seq и режимом Accept-Ranges none, поэтому MPD, VLC, Snapcast и колонки играют его как обычный поток.
- Semantic refs в REST API. Цели адресуются semantic refs (mix:*, station:*, radio:*, replay:*, chart:*, history:*, mood:*, catalog:*, library:*) без привязки к языку, один конфиг работает в любой локали.
- Встроенные /mcp и /v1/voice. Streamable HTTP MCP-сервер (/mcp на 7 инструментов и tonearm://now-playing) для ИИ-агентов и быстрый /v1/voice webhook (~100 мс) для умных колонок без задержки LLM.
- Наблюдаемость. Пробы /healthz и /readyz, метрики Prometheus на /metrics и ночной мягкий перезапуск Chrome держат длинные сессии в порядке.
- Безопасность fail-closed. Rust edition 2024 с unsafe_code = forbid, раздельные admin Bearer и read-only stream-токен, защита Host/Origin от DNS-rebinding и локальный Dockerfile.

## Сравнение

| Критерий | tonearm | AirPlay | Music Assistant |
|---|---|---|---|
| Headless Linux / без iPhone | Да | Нет, нужен iOS или macOS | Зависит от провайдера |
| Поток для любых плееров | HTTP/MP3 /live.mp3 | Только AirPlay-приемники | Внутренний стек MA |
| Semantic refs и REST/SSE | Да, mix:*, station:*, replay:* | Нет | Внутренний API |
| Качество и задержка | Lossy MP3, несколько секунд | ALAC/AAC | Зависит от источника |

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

Lossy MP3 после повторного кодирования, буферная задержка несколько секунд. Без Lossless и Atmos, потому что браузерный путь перекодирует звук в MP3.

### Почему нет готового образа в GHCR?

Лицензии Chrome и Widevine запрещают распространение. В репозитории только код tonearm под Apache-2.0 и локальный Dockerfile, образ вы собираете сами.

### Можно ли выставить в интернет и скачивать треки?

Нет. Только LAN или VPN, один аккаунт и один поток. Это не загрузчик и не риппер, а мост воспроизведения.

Source: https://github.com/websanya/tonearm

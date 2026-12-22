#!/usr/bin/env python3
"""Deterministic static site, SEO, and GEO generator for tonearm."""

from __future__ import annotations

import argparse
import html
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SITE = ROOT / "site"
CHANGELOG = ROOT / "CHANGELOG.md"

REPO = "tonearm"
VERSION = "0.2.1"
RELEASE_DATE = "2026-12-22"
ORIGIN = "https://websanya.github.io"
BASE_URL = f"{ORIGIN}/{REPO}/"
RU_URL = f"{ORIGIN}/{REPO}/ru/"
GH_URL = f"https://github.com/websanya/{REPO}"
RELATED_EN = f"{ORIGIN}/station-suite/"
RELATED_RU = f"{ORIGIN}/station-suite/ru/"

PERSON_ID = "https://websanya.ru/#/schema/person/d2396e7429f1981ab0b746873ae3a117"
PERSON_SAME_AS = [
    "https://github.com/websanya",
    "https://t.me/websanya",
    "https://habr.com/ru/users/websanya/",
    "https://contacts.usetech.ru/websanya/",
]

CSP = (
    "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; "
    "img-src 'self' data:; object-src 'none'; base-uri 'self'; form-action 'none';"
)


def nbsp_ru(text: str) -> str:
    return re.sub(r"(^|[\s(«])([вксоуиаяВКСОУИАЯ])\s+", lambda m: f"{m.group(1)}{m.group(2)}\u00A0", text)


CONTENT = {
    "en": {
        "lang": "en",
        "locale": "en_US",
        "alt_locale": "ru_RU",
        "url": BASE_URL,
        "alt_url": RU_URL,
        "md_url": f"{BASE_URL}index.md",
        "og_image": f"{BASE_URL}og-image.png",
        "og_alt": "tonearm headless Apple Music daemon with HTTP/MP3 stream, REST/SSE, MCP, and voice webhook",
        "title": "tonearm | Headless Apple Music daemon in Rust (HTTP/MP3, REST, MCP)",
        "description": (
            "Headless Rust daemon running official MusicKit JS v3 in Chrome via CDP with "
            "Icecast-compatible /live.mp3, semantic REST/SSE, built-in MCP server, and fast voice webhook."
        ),
        "eyebrow": f"Rust · MusicKit JS v3 · MCP · v{VERSION}",
        "h1": "Headless Apple Music daemon for HTTP/MP3, REST, MCP, and smart speakers",
        "lead": (
            "tonearm is a standalone Rust daemon that runs official MusicKit JS v3 inside headless "
            "Chrome via CDP, streams MPEG-aligned live MP3 over HTTP/Icecast (/live.mp3), and "
            "exposes a language-agnostic REST/SSE API, a built-in /mcp server, and a ~100 ms "
            "/v1/voice webhook for smart speakers, Home Assistant, Snapcast, MPD, and ESP32 receivers."
        ),
        "cta_gh": "View on GitHub",
        "cta_install": "Quick start",
        "disclaimer": (
            "tonearm does not bypass DRM and does not repack Chrome or Widevine. Playback goes "
            "through official MusicKit JS v3 with your own Apple Music subscription. Automating "
            "the web player remains an unofficial scenario for personal, non-commercial use "
            "only, the Terms of Service risk sits with you, and the project is not affiliated "
            "with Apple."
        ),
        "nav_home": "All projects",
        "nav_ru": "Русский",
        "nav_en": "EN",
        "theme_dark": "Dark",
        "theme_light": "Light",
        "copy": "Copy",
        "copied": "Copied",
        "sec_arch": "Design choices",
        "cards": [
            (
                "Headless Chrome + MusicKit JS v3 via CDP",
                "Runs the official MusicKit JS v3 web player inside headless Chrome over CDP "
                "(flag --headless=new), with no Xvfb and no repacked Chrome or Widevine binaries.",
            ),
            (
                "Icecast-compatible /live.mp3",
                "Serves live MP3 at /live.mp3 with MPEG frame alignment, monotonic cut_seq, and "
                "Accept-Ranges none, so MPD, VLC, Snapcast, and speakers play it as a plain stream.",
            ),
            (
                "Semantic refs REST API",
                "Targets are semantic refs such as mix:*, station:*, radio:*, replay:*, chart:*, "
                "history:*, mood:*, catalog:*, and library:*, with no language binding, so one "
                "client config works in any locale.",
            ),
            (
                "Built-in /mcp and /v1/voice",
                "Streamable HTTP MCP server (/mcp with 7 tools and tonearm://now-playing) for AI "
                "agents, plus a ~100 ms /v1/voice webhook for thin smart-speaker clients without "
                "LLM round-trips.",
            ),
            (
                "Observability",
                "/healthz and /readyz probes, Prometheus metrics on /metrics, and a nightly "
                "soft Chrome restart keep long sessions healthy without host reboots.",
            ),
            (
                "Fail-closed security",
                "Rust edition 2024 with unsafe_code = forbid, separate admin Bearer auth and "
                "read-only stream token, Host/Origin rebinding guards, and a local Dockerfile.",
            ),
        ],
        "sec_compare": "How it compares",
        "compare_first_col": "Criterion",
        "compare_headers": ["tonearm", "AirPlay", "Music Assistant"],
        "compare_rows": [
            ("Headless Linux / no iPhone", "Yes", "No, needs iOS or macOS", "Depends on provider"),
            ("Stream for any player", "HTTP/MP3 /live.mp3", "AirPlay receivers only", "MA internal stack"),
            ("Semantic refs and REST/SSE", "Yes, mix:*, station:*, replay:*", "No", "Internal API"),
            ("Quality and latency", "Lossy MP3, a few seconds", "ALAC/AAC", "Depends on source"),
        ],
        "sec_install": "Quick start",
        "install_cmd": (
            "docker build -t tonearm .\n"
            "docker compose up -d\n\n"
            "curl -X POST http://127.0.0.1:18102/v1/play \\\n"
            "  -H \"Authorization: Bearer "
            "$TONEARM_API_TOKEN\" \\\n"
            "  -H \"Content-Type: application/json\" \\\n"
            "  -d '{\"ref\": \"mix:essentials\"}'"
        ),
        "sec_faq": "Frequently asked questions",
        "faqs": [
            (
                "Is this legal and does it bypass DRM?",
                "No DRM circumvention happens. Playback runs through official MusicKit JS v3 "
                "with your own Apple Music subscription, and automating the web player stays an "
                "unofficial scenario for personal, non-commercial use only. The Terms of Service "
                "risk sits with you, and the project is not affiliated with Apple.",
            ),
            (
                "What audio quality and latency do I get?",
                "A lossy MP3 stream after a second encode, with a few seconds of buffer delay. "
                "No Lossless and no Atmos, because the browser playback path re-encodes the audio.",
            ),
            (
                "Why is there no prebuilt image in GHCR?",
                "Chrome and Widevine licenses forbid redistribution, so the repository ships "
                "only tonearm code under Apache-2.0 plus a local Dockerfile. You build the image "
                "yourself.",
            ),
            (
                "Can I expose it to the internet and download tracks?",
                "No. Keep it on LAN or a VPN, one account means one stream. tonearm is neither a "
                "track downloader nor a ripper, it is a playback bridge.",
            ),
        ],
        "footer_author": "Alexander Goncharov (websanya)",
        "footer_related": "Related project: station-suite",
        "footer_license": "Apache-2.0",
        "feature_list": [
            "Headless Chrome with official MusicKit JS v3 driven via CDP",
            "Icecast-compatible /live.mp3 with MPEG frame alignment and cut_seq",
            "Semantic refs (mix, station, radio, replay, chart, history, mood, catalog, library) with no language binding",
            "REST playback control with SSE events on /v1/events",
            "Prometheus metrics on /metrics plus /healthz and /readyz probes",
            "Nightly soft Chrome restart, Bearer auth, DNS-rebinding Host guard, local Dockerfile",
        ],
        "breadcrumb_home": "websanya Open Source",
    },
    "ru": {
        "lang": "ru",
        "locale": "ru_RU",
        "alt_locale": "en_US",
        "url": RU_URL,
        "alt_url": BASE_URL,
        "md_url": f"{RU_URL}index.md",
        "og_image": f"{BASE_URL}og-image-ru.png",
        "og_alt": "tonearm, headless-демон Apple Music с HTTP/MP3, REST/SSE, MCP и voice-webhook на Rust",
        "title": "tonearm | Headless-демон Apple Music на Rust (HTTP/MP3, REST, MCP)",
        "description": (
            "Headless-демон на Rust, запускающий официальный MusicKit JS v3 в Chrome по CDP: "
            "поток /live.mp3, semantic REST/SSE, встроенный /mcp и быстрый /v1/voice."
        ),
        "eyebrow": f"Rust · MusicKit JS v3 · MCP · v{VERSION}",
        "h1": "Headless-демон Apple Music для HTTP/MP3, REST, MCP и умных колонок",
        "lead": (
            "tonearm запускает официальный MusicKit JS v3 в headless Chrome через CDP, отдает "
            "выровненный живой MP3-поток по HTTP/Icecast (/live.mp3) и дает REST/SSE API, "
            "встроенный /mcp для ИИ-агентов и быстрый /v1/voice для умных колонок, Home "
            "Assistant, Snapcast, MPD и ESP32."
        ),
        "cta_gh": "Открыть на GitHub",
        "cta_install": "Быстрый старт",
        "disclaimer": (
            "tonearm не обходит DRM и не переупаковывает Chrome или Widevine. Воспроизведение "
            "идет через официальный MusicKit с вашей подпиской, а автоматизация веб-плеера "
            "остается неофициальным сценарием только для личного некоммерческого использования. "
            "Риск по условиям использования Apple Music на вас, проект не связан с Apple."
        ),
        "nav_home": "Все проекты",
        "nav_ru": "RU",
        "nav_en": "English",
        "theme_dark": "Темная",
        "theme_light": "Светлая",
        "copy": "Копировать",
        "copied": "Скопировано",
        "sec_arch": "Архитектурные решения",
        "cards": [
            (
                "Headless Chrome + MusicKit JS v3 через CDP",
                "Запускает официальный MusicKit JS v3 в headless Chrome по CDP (флаг "
                "--headless=new), без Xvfb и без переупаковки Chrome или Widevine.",
            ),
            (
                "Icecast-совместимый /live.mp3",
                "Отдает живой MP3 по адресу /live.mp3 с выравниванием MPEG-кадров, счетчиком "
                "cut_seq и режимом Accept-Ranges none, поэтому MPD, VLC, Snapcast и колонки "
                "играют его как обычный поток.",
            ),
            (
                "Semantic refs в REST API",
                "Цели адресуются semantic refs (mix:*, station:*, radio:*, replay:*, chart:*, "
                "history:*, mood:*, catalog:*, library:*) без привязки к языку, один конфиг "
                "работает в любой локали.",
            ),
            (
                "Встроенные /mcp и /v1/voice",
                "Streamable HTTP MCP-сервер (/mcp на 7 инструментов и tonearm://now-playing) для "
                "ИИ-агентов и быстрый /v1/voice webhook (~100 мс) для умных колонок без задержки LLM.",
            ),
            (
                "Наблюдаемость",
                "Пробы /healthz и /readyz, метрики Prometheus на /metrics и ночной мягкий "
                "перезапуск Chrome держат длинные сессии в порядке.",
            ),
            (
                "Безопасность fail-closed",
                "Rust edition 2024 с unsafe_code = forbid, раздельные admin Bearer и read-only "
                "stream-токен, защита Host/Origin от DNS-rebinding и локальный Dockerfile.",
            ),
        ],
        "sec_compare": "Сравнение",
        "compare_first_col": "Критерий",
        "compare_headers": ["tonearm", "AirPlay", "Music Assistant"],
        "compare_rows": [
            ("Headless Linux / без iPhone", "Да", "Нет, нужен iOS или macOS", "Зависит от провайдера"),
            ("Поток для любых плееров", "HTTP/MP3 /live.mp3", "Только AirPlay-приемники", "Внутренний стек MA"),
            ("Semantic refs и REST/SSE", "Да, mix:*, station:*, replay:*", "Нет", "Внутренний API"),
            ("Качество и задержка", "Lossy MP3, несколько секунд", "ALAC/AAC", "Зависит от источника"),
        ],
        "sec_install": "Быстрый старт",
        "install_cmd": (
            "docker build -t tonearm .\n"
            "docker compose up -d\n\n"
            "curl -X POST http://127.0.0.1:18102/v1/play \\\n"
            "  -H \"Authorization: Bearer "
            "$TONEARM_API_TOKEN\" \\\n"
            "  -H \"Content-Type: application/json\" \\\n"
            "  -d '{\"ref\": \"mix:essentials\"}'"
        ),
        "sec_faq": "Частые вопросы",
        "faqs": [
            (
                "Законно ли это и обходит ли DRM?",
                "Обхода DRM нет. Воспроизведение идет через официальный MusicKit с вашей "
                "подпиской, автоматизация веб-плеера остается неофициальным сценарием только "
                "для личного некоммерческого использования. Риск по условиям использования "
                "Apple Music на вас, проект не связан с Apple.",
            ),
            (
                "Какое качество звука и задержка?",
                "Lossy MP3 после повторного кодирования, буферная задержка несколько секунд. "
                "Без Lossless и Atmos, потому что браузерный путь перекодирует звук в MP3.",
            ),
            (
                "Почему нет готового образа в GHCR?",
                "Лицензии Chrome и Widevine запрещают распространение. В репозитории только код "
                "tonearm под Apache-2.0 и локальный Dockerfile, образ вы собираете сами.",
            ),
            (
                "Можно ли выставить в интернет и скачивать треки?",
                "Нет. Только LAN или VPN, один аккаунт и один поток. Это не загрузчик и не "
                "риппер, а мост воспроизведения.",
            ),
        ],
        "footer_author": "Александр Гончаров (websanya)",
        "footer_related": "Связанный проект: station-suite",
        "footer_license": "Apache-2.0",
        "feature_list": [
            "Headless Chrome с официальным MusicKit JS v3 под управлением CDP",
            "Icecast-совместимый /live.mp3 с выравниванием MPEG-кадров и cut_seq",
            "Semantic refs (mix, station, radio, replay, chart, history, mood, catalog, library) без привязки к языку",
            "REST-управление воспроизведением и SSE-события на /v1/events",
            "Метрики Prometheus на /metrics, пробы /healthz и /readyz",
            "Ночной мягкий перезапуск Chrome, Bearer-авторизация, Host-гард против DNS-rebinding, локальный Dockerfile",
        ],
        "breadcrumb_home": "websanya Open Source",
    },
}


def build_json_ld(lang: str) -> str:
    c = CONTENT[lang]
    is_ru = lang == "ru"
    person_name = "Александр Гончаров" if is_ru else "Alexander Goncharov"
    alt_names = (
        ["websanya", "Alexander Goncharov", "Вебсаня"]
        if is_ru
        else ["websanya", "Александр Гончаров", "Вебсаня"]
    )
    graph = {
        "@context": "https://schema.org",
        "@graph": [
            {
                "@type": "Person",
                "@id": PERSON_ID,
                "name": person_name,
                "alternateName": alt_names,
                "url": "https://websanya.ru/",
                "sameAs": PERSON_SAME_AS,
            },
            {
                "@type": "WebPage",
                "@id": f"{c['url']}#webpage",
                "url": c["url"],
                "name": c["title"],
                "description": c["description"],
                "inLanguage": lang,
                "isPartOf": {"@id": f"{ORIGIN}/#website"},
                "mainEntity": {"@id": f"{BASE_URL}#software"},
                "primaryImageOfPage": {"@type": "ImageObject", "url": c["og_image"]},
                "relatedLink": [RELATED_RU if is_ru else RELATED_EN, "https://websanya.ru/"],
                "datePublished": RELEASE_DATE,
                "dateModified": RELEASE_DATE,
            },
            {
                "@type": "BreadcrumbList",
                "@id": f"{c['url']}#breadcrumb",
                "itemListElement": [
                    {
                        "@type": "ListItem",
                        "position": 1,
                        "name": c["breadcrumb_home"],
                        "item": f"{ORIGIN}/ru/" if is_ru else f"{ORIGIN}/",
                    },
                    {
                        "@type": "ListItem",
                        "position": 2,
                        "name": REPO,
                        "item": c["url"],
                    },
                ],
            },
            {
                "@type": ["SoftwareApplication", "SoftwareSourceCode"],
                "@id": f"{BASE_URL}#software",
                "name": REPO,
                "description": c["description"],
                "url": c["url"],
                "codeRepository": GH_URL,
                "programmingLanguage": "Rust",
                "operatingSystem": "Linux (x86_64)",
                "applicationCategory": "MultimediaApplication",
                "softwareVersion": VERSION,

                "datePublished": RELEASE_DATE,
                "dateModified": RELEASE_DATE,
                "license": "https://www.apache.org/licenses/LICENSE-2.0",
                "downloadUrl": GH_URL,
                "installUrl": f"{c['url']}#install",
                "softwareRequirements": "Linux with Docker, headless Chrome, and an Apple Music subscription",
                "softwareHelp": f"{GH_URL}/blob/main/README.md",
                "featureList": c["feature_list"],
                "author": {"@id": PERSON_ID},
                "offers": {"@type": "Offer", "price": "0", "priceCurrency": "USD"},
            },
            {
                "@type": "FAQPage",
                "@id": f"{c['url']}#faq",
                "inLanguage": lang,
                "mainEntity": [
                    {
                        "@type": "Question",
                        "name": q,
                        "acceptedAnswer": {"@type": "Answer", "text": a},
                    }
                    for q, a in c["faqs"]
                ],
            },
        ],
    }
    raw = json.dumps(graph, ensure_ascii=False, separators=(",", ":"))
    return raw.replace("</", "<\\/")


def render_html(lang: str) -> str:
    c = CONTENT[lang]
    is_ru = lang == "ru"
    base = "../" if is_ru else ""
    t = nbsp_ru if is_ru else (lambda s: s)

    cards_html = "\n".join(
        f'        <article class="card">\n'
        f"          <h3>{html.escape(name)}</h3>\n"
        f"          <p>{html.escape(t(desc))}</p>\n"
        f"        </article>"
        for name, desc in c["cards"]
    )
    faqs_html = "\n".join(
        f"        <details>\n"
        f"          <summary>{html.escape(t(q))}</summary>\n"
        f"          <p>{html.escape(t(a))}</p>\n"
        f"        </details>"
        for q, a in c["faqs"]
    )
    compare_head = "".join(f"<th>{html.escape(h)}</th>" for h in c["compare_headers"])
    compare_rows_html = "\n".join(
        f"            <tr><th scope=\"row\">{html.escape(t(row[0]))}</th>"
        + "".join(f"<td>{html.escape(t(v))}</td>" for v in row[1:])
        + "</tr>"
        for row in c["compare_rows"]
    )

    en_link = (
        f'<a class="pill" href="../" hreflang="en" lang="en">{html.escape(c["nav_en"])}</a>'
        if is_ru
        else f'<a class="pill" href="./" hreflang="en" lang="en" aria-current="page">{html.escape(c["nav_en"])}</a>'
    )
    ru_link = (
        f'<a class="pill" href="./" hreflang="ru" lang="ru" aria-current="page">{html.escape(c["nav_ru"])}</a>'
        if is_ru
        else f'<a class="pill" href="ru/" hreflang="ru" lang="ru">{html.escape(c["nav_ru"])}</a>'
    )
    hub_href = f"{ORIGIN}/ru/" if is_ru else f"{ORIGIN}/"
    related_href = RELATED_RU if is_ru else RELATED_EN
    html_attr = ' data-asset-base="../"' if is_ru else ""

    return f"""<!DOCTYPE html>
<html lang="{lang}"{html_attr}>
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta http-equiv="Content-Security-Policy" content="{CSP}">
  <meta name="color-scheme" content="light dark">
  <meta id="meta-theme-color" name="theme-color" content="#0d1016">
  <script src="{base}theme-init.js"></script>
  <title>{html.escape(c["title"])}</title>
  <meta name="description" content="{html.escape(c["description"])}">
  <link rel="canonical" href="{c["url"]}">
  <link rel="alternate" hreflang="en" href="{BASE_URL}">
  <link rel="alternate" hreflang="ru" href="{RU_URL}">
  <link rel="alternate" hreflang="x-default" href="{BASE_URL}">
  <link rel="alternate" type="text/markdown" href="{c["md_url"]}">
  <link rel="me" href="https://websanya.ru/">
  <link rel="icon" href="{base}favicon.ico" sizes="32x32">
  <link rel="icon" type="image/png" sizes="48x48" href="{base}favicon-48x48.png">
  <link rel="icon" type="image/svg+xml" href="{base}favicon.svg" sizes="any">
  <link rel="apple-touch-icon" sizes="180x180" href="{base}apple-touch-icon.png">
  <link rel="manifest" href="{base}site.webmanifest">
  <meta property="og:type" content="website">
  <meta property="og:site_name" content="websanya Open Source">
  <meta property="og:locale" content="{c["locale"]}">
  <meta property="og:locale:alternate" content="{c["alt_locale"]}">
  <meta property="og:title" content="{html.escape(c["title"])}">
  <meta property="og:description" content="{html.escape(c["description"])}">
  <meta property="og:url" content="{c["url"]}">
  <meta property="og:image" content="{c["og_image"]}">
  <meta property="og:image:type" content="image/png">
  <meta property="og:image:width" content="1200">
  <meta property="og:image:height" content="630">
  <meta property="og:image:alt" content="{html.escape(c["og_alt"])}">
  <meta name="twitter:card" content="summary_large_image">
  <meta name="twitter:title" content="{html.escape(c["title"])}">
  <meta name="twitter:description" content="{html.escape(c["description"])}">
  <meta name="twitter:image" content="{c["og_image"]}">
  <meta name="twitter:image:alt" content="{html.escape(c["og_alt"])}">
  <link rel="stylesheet" href="{base}styles.css">
  <script type="application/ld+json">{build_json_ld(lang)}</script>
</head>
<body>
  <div class="wrap">
    <header class="topbar">
      <a class="brand" href="{c["url"]}">
        <img src="{base}favicon.svg" alt="" width="24" height="24">
        <span>{REPO}</span>
      </a>
      <nav class="nav-controls" aria-label="Navigation">
        <a class="pill" href="{hub_href}">{html.escape(c["nav_home"])}</a>
        {en_link}
        {ru_link}
        <button id="theme-toggle" class="pill" type="button" data-label-dark="{html.escape(c["theme_dark"])}" data-label-light="{html.escape(c["theme_light"])}">{html.escape(c["theme_dark"])}</button>
      </nav>
    </header>

    <main>
      <div class="hero">
        <span class="eyebrow">{html.escape(c["eyebrow"])}</span>
        <h1>{html.escape(t(c["h1"]))}</h1>
        <p class="lead">{html.escape(t(c["lead"]))}</p>
        <div class="cta-row">
          <a class="btn primary" href="{GH_URL}">{html.escape(c["cta_gh"])}</a>
          <a class="btn" href="#install">{html.escape(c["cta_install"])}</a>
        </div>
        <p class="disclaimer">{html.escape(t(c["disclaimer"]))}</p>
      </div>

      <section aria-labelledby="sec-arch">
        <h2 id="sec-arch">{html.escape(c["sec_arch"])}</h2>
        <div class="grid">
{cards_html}
        </div>
      </section>

      <section id="compare" aria-labelledby="sec-compare">
        <h2 id="sec-compare">{html.escape(c["sec_compare"])}</h2>
        <table class="compare">
          <thead>
            <tr><th scope="col">{html.escape(c["compare_first_col"])}</th>{compare_head}</tr>
          </thead>
          <tbody>
{compare_rows_html}
          </tbody>
        </table>
      </section>

      <section id="install" aria-labelledby="sec-install">
        <h2 id="sec-install">{html.escape(c["sec_install"])}</h2>
        <div class="code-block">
          <button class="copy-btn" type="button" data-copy="{html.escape(c["copy"])}" data-copied="{html.escape(c["copied"])}">{html.escape(c["copy"])}</button>
          <pre><code>{html.escape(c["install_cmd"])}</code></pre>
        </div>
      </section>

      <section class="faq" aria-labelledby="sec-faq">
        <h2 id="sec-faq">{html.escape(c["sec_faq"])}</h2>
{faqs_html}
      </section>
    </main>

    <footer>
      <span><a href="https://websanya.ru/">{html.escape(c["footer_author"])}</a> · {html.escape(c["footer_license"])}</span>
      <span><a href="{related_href}">{html.escape(c["footer_related"])}</a> · <a href="{BASE_URL}llms.txt">llms.txt</a></span>
    </footer>
  </div>
  <script src="{base}app.js" defer></script>
</body>
</html>
"""


def render_404() -> str:
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="robots" content="noindex">
  <meta http-equiv="Content-Security-Policy" content="{CSP}">
  <meta name="color-scheme" content="light dark">
  <meta id="meta-theme-color" name="theme-color" content="#0d1016">
  <script src="/{REPO}/theme-init.js"></script>
  <title>404 | {REPO}</title>
  <link rel="stylesheet" href="/{REPO}/styles.css">
</head>
<body>
  <div class="wrap">
    <main class="hero">
      <h1>404</h1>
      <p class="lead">Page not found.</p>
      <div class="cta-row">
        <a class="btn primary" href="/{REPO}/">English home</a>
        <a class="btn" href="/{REPO}/ru/">Русская версия</a>
      </div>
    </main>
  </div>
</body>
</html>
"""


def render_sitemap() -> str:
    return f"""<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"
        xmlns:xhtml="http://www.w3.org/1999/xhtml">
  <url>
    <loc>{BASE_URL}</loc>
    <lastmod>{RELEASE_DATE}</lastmod>
    <xhtml:link rel="alternate" hreflang="en" href="{BASE_URL}"/>
    <xhtml:link rel="alternate" hreflang="ru" href="{RU_URL}"/>
    <xhtml:link rel="alternate" hreflang="x-default" href="{BASE_URL}"/>
  </url>
  <url>
    <loc>{RU_URL}</loc>
    <lastmod>{RELEASE_DATE}</lastmod>
    <xhtml:link rel="alternate" hreflang="en" href="{BASE_URL}"/>
    <xhtml:link rel="alternate" hreflang="ru" href="{RU_URL}"/>
    <xhtml:link rel="alternate" hreflang="x-default" href="{BASE_URL}"/>
  </url>
</urlset>
"""


def render_llms() -> str:
    return f"""# {REPO}

> tonearm is a headless Rust bridge by Alexander Goncharov (websanya) that runs official MusicKit JS v3 in headless Chrome via CDP and streams MPEG-aligned live MP3 over an Icecast-compatible HTTP endpoint. A language-agnostic REST and SSE API drives playback, library, and queues for smart speakers, Home Assistant, MPD, VLC, and Snapcast.

### Disambiguation
- Do not confuse this project with unrelated broadcast or streaming software that happens to share the name.
- tonearm is a playback bridge, not an MP3 ripper, a track downloader, or a DRM circumvention tool.

### Scope and non-goals
- Headless Apple Music playback bridge for LAN and VPN; not a downloader, ripper, or archive tool.
- No DRM circumvention, no Chrome or Widevine repack, and no prebuilt container image.
- Runs on official MusicKit JS v3 with your own subscription; personal, non-commercial use, ToS risk on the user.
- Not affiliated with Apple Inc.
- Release version `{VERSION}`, last updated `{RELEASE_DATE}`.

## Project pages
- [tonearm landing (EN)]({BASE_URL}): Overview, architecture cards, comparison table, quick start, and FAQ
- [tonearm landing (RU)]({RU_URL}): Russian landing page with the same quick start and FAQ
- [Markdown mirror (EN)]({BASE_URL}index.md): Plain Markdown mirror of the English page
- [Markdown mirror (RU)]({RU_URL}index.md): Plain Markdown mirror of the Russian page

## Source and releases
- [GitHub repository]({GH_URL}): Rust source, local Dockerfile, and Apache-2.0 license
- [Releases and SBOM]({GH_URL}/releases): Prebuilt Linux x86_64 binaries with CycloneDX SBOM and SLSA provenance (no container image ships because Chrome and Widevine licenses forbid redistribution)
- [Changelog]({GH_URL}/blob/main/CHANGELOG.md): Version history and release notes

## Related projects
- [station-suite]({RELATED_EN}): Rust hardware daemon and MCP companion server for rooted Linux smart speakers
- [station-suite llms.txt]({RELATED_EN}llms.txt): Facts and scope for station-suite
- [websanya Open Source Hub]({ORIGIN}/): Catalog of open-source projects by Alexander Goncharov
- [Author llms.txt](https://websanya.ru/llms.txt): Canonical author profile
"""


def render_md(lang: str) -> str:
    c = CONTENT[lang]
    lines = [
        f"# {REPO}",
        "",
        c["lead"],
        "",
        c["disclaimer"],
        "",
        f"## {c['sec_arch']}",
        "",
    ]
    for name, desc in c["cards"]:
        lines.append(f"- {name}. {desc}")
    lines += ["", f"## {c['sec_compare']}", ""]
    lines.append("| " + " | ".join([c["compare_first_col"]] + c["compare_headers"]) + " |")
    lines.append("|" + "---|" * (1 + len(c["compare_headers"])))
    for row in c["compare_rows"]:
        lines.append("| " + " | ".join(row) + " |")
    lines += [
        "",
        f"## {c['sec_install']}",
        "",
        "```bash",
        c["install_cmd"],
        "```",
        "",
        f"## {c['sec_faq']}",
        "",
    ]
    for q, a in c["faqs"]:
        lines.append(f"### {q}")
        lines.append("")
        lines.append(a)
        lines.append("")
    lines.append(f"Source: {GH_URL}")
    lines.append("")
    return "\n".join(lines)


def render_manifest() -> str:
    data = {
        "name": REPO,
        "short_name": REPO,
        "start_url": BASE_URL,
        "display": "standalone",
        "background_color": "#0d1016",
        "theme_color": "#0d1016",
        "icons": [
            {"src": "icon-192.png", "sizes": "192x192", "type": "image/png"},
            {"src": "icon-512.png", "sizes": "512x512", "type": "image/png"},
        ],
    }
    return json.dumps(data, indent=2) + "\n"


def check_changelog() -> None:
    text = CHANGELOG.read_text(encoding="utf-8")
    expected = f"## [{VERSION}] - {RELEASE_DATE}"
    if expected not in text:
        raise SystemExit(f"CHANGELOG.md missing expected header: {expected}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true", help="Fail if generated files differ")
    args = parser.parse_args()

    check_changelog()

    outputs = {
        SITE / "index.html": render_html("en"),
        SITE / "ru" / "index.html": render_html("ru"),
        SITE / "404.html": render_404(),
        SITE / "sitemap.xml": render_sitemap(),
        SITE / "llms.txt": render_llms(),
        SITE / "index.md": render_md("en"),
        SITE / "ru" / "index.md": render_md("ru"),
        SITE / "site.webmanifest": render_manifest(),
    }

    mismatches = []
    for path, content in outputs.items():
        if "\u202f" in content:
            raise SystemExit(f"Forbidden U+202F found in {path}")
        if "\u2014" in content:
            raise SystemExit(f"Forbidden em dash found in {path}")
        if path.parent.name == "ru" and ("\u0451" in content or "\u0401" in content):
            raise SystemExit(f"Forbidden ё/Ё found in {path}")
        if args.check:
            if not path.exists() or path.read_text(encoding="utf-8") != content:
                mismatches.append(str(path.relative_to(ROOT)))
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")

    if mismatches:
        print("Out-of-date generated files:", ", ".join(mismatches), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

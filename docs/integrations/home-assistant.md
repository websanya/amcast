# Home Assistant integration

`tonearm` works with Home Assistant without `pywidevine`, Android `.wvd` keys, or custom add-ons. Any `media_player` entity (Sonos, Cast, DLNA, MPD, Snapcast, Music Assistant) can play `/live.mp3` or `/live.flac` while REST commands control playback. `/live.flac` encodes the captured 48 kHz 16-bit stereo PulseAudio sink PCM as FLAC to avoid a second lossy encode (AAC to MP3); web MusicKit JS v3 still decodes AAC 256 kbps, so it is not Apple Music Lossless ALAC or Dolby Atmos. Use `/live.flac` where the player decodes FLAC.

## 1. Define REST commands in `configuration.yaml`

```yaml
rest_command:
  tonearm_play:
    url: "http://192.168.1.10:18102/v1/play"
    method: POST
    headers:
      Authorization: "Bearer !secret tonearm_token"
      Content-Type: "application/json"
    payload: '{"ref": "{{ ref }}", "query": "{{ query | default(\"\") }}"}'

  tonearm_control:
    url: "http://192.168.1.10:18102/v1/control"
    method: POST
    headers:
      Authorization: "Bearer !secret tonearm_token"
      Content-Type: "application/json"
    payload: '{"action": "{{ action }}", "minutes": {{ minutes | default(0) }}}'
```

## 2. Script to play a mix on any Home Assistant speaker

```yaml
script:
  play_morning_essentials:
    alias: Play Your Essentials
    sequence:
      - service: rest_command.tonearm_play
        data:
          ref: "mix:essentials"
      - service: media_player.play_media
        target:
          entity_id: media_player.living_room
        data:
          media_content_id: "http://192.168.1.10:18102/live.mp3?token=YOUR_STREAM_TOKEN"
          media_content_type: "music"
```

Replace `live.mp3` with `live.flac` in `media_content_id` where the target player decodes FLAC (the underlying web source is still AAC 256 kbps).

## 3. Useful semantic refs for automations

- Morning wake-up: `mix:get-up` or `mix:essentials`
- Focus / work block: `mood:focus`
- Evening wind-down with sleep timer: `mood:sleep`, followed by `tonearm_control` with `action: sleep_timer` and `minutes: 30`
- Personal radio: `station:personal` or `station:discovery`
- Live radio: `radio:apple-music-1`, `radio:hits`, `radio:chill`

## 4. State tracking

Subscribe to `GET /v1/events` (Server-Sent Events) or poll `GET /v1/state` to display the current track and artist on dashboards or Waybar/ESPHome displays.

## 5. Non-disruptive queue edits

`PATCH /v1/queue` moves, removes, or clears queue items while playback continues (`op` values `move` with `from` and `to`, `remove` with `index`, or `clear`). An optional `expectedId` guard returns `409 Conflict` when the queue no longer matches. `DELETE /v1/queue/{index}` removes a single item and `DELETE /v1/queue` clears the queue.

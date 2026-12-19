# Snapcast, MPD, VLC, and ESP32 receivers

`tonearm` exposes a continuous, MPEG frame-aligned MP3 stream at `/live.mp3` with `Accept-Ranges: none` and `Cache-Control: no-cache, no-store`, so standard network audio tools treat it as an Icecast radio mount.

## Snapcast (multiroom Linux audio)

Add a `pipe` or `meta` source backed by `ffmpeg` in `/etc/snapserver.conf`:

```ini
[stream]
source = pipe:///tmp/snapfifo?name=Tonearm&sampleformat=48000:16:2
```

Feed `/live.mp3` into `/tmp/snapfifo` (or use a `systemd` service):

```bash
ffmpeg -reconnect 1 -reconnect_streamed 1 -reconnect_delay_max 5 \
  -headers "Authorization: Bearer $TONEARM_API_TOKEN\r\n" \
  -i http://127.0.0.1:18102/live.mp3 \
  -f s16le -ar 48000 -ac 2 /tmp/snapfifo
```

## MPD / `mpc`

```bash
mpc add "http://127.0.0.1:18102/live.mp3?token=$TONEARM_API_TOKEN"
mpc play
```

## Linux desktop (`mpv` + Waybar)

Play without an Electron desktop client:

```bash
mpv --no-video --http-header-fields="Authorization: Bearer $TONEARM_API_TOKEN" \
  http://127.0.0.1:18102/live.mp3
```

Trigger actions from window-manager keybindings (Hyprland / Sway / i3):

```bash
curl -s -X POST http://127.0.0.1:18102/v1/control \
  -H "Authorization: Bearer $TONEARM_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"action":"next"}'
```

## ESP32 internet radio receivers

Microcontrollers like ESP32 (`ESP32-audioI2S`) cannot run Widevine or MusicKit JS, but they decode plain HTTP MP3 streams directly. Point the receiver at `http://<lan-ip>:18102/live.mp3?token=<token>` and map physical buttons or rotary encoders to `POST /v1/play` and `POST /v1/control`.

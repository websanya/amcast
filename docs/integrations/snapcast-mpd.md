# Snapcast, MPD, VLC, and ESP32 receivers

`tonearm` exposes a continuous, MPEG frame-aligned MP3 stream at `/live.mp3` with `Accept-Ranges: none` and `Cache-Control: no-cache, no-store`, so standard network audio tools treat it as an Icecast radio mount. A FLAC variant is available at `/live.flac` (`audio/flac`), encoding the captured 48 kHz 16-bit stereo PulseAudio sink PCM without a second lossy encode (AAC to MP3). Web MusicKit JS v3 still decodes AAC 256 kbps, so `/live.flac` is not Apple Music Lossless (ALAC) or Dolby Atmos.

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

For the FLAC path, swap `/live.mp3` for `/live.flac` in the command above. `ffmpeg` decodes the FLAC stream to the same `s16le` 48 kHz stereo PCM, so the pipe settings stay unchanged.

## MPD / `mpc`

```bash
mpc add "http://127.0.0.1:18102/live.mp3?token=$TONEARM_STREAM_TOKEN"
# or the FLAC stream (sink PCM without a second lossy encode, AAC to MP3)
mpc add "http://127.0.0.1:18102/live.flac?token=$TONEARM_STREAM_TOKEN"
mpc play
```

## Linux desktop (`mpv` + Waybar)

Play without an Electron desktop client:

```bash
mpv --no-video --http-header-fields="Authorization: Bearer $TONEARM_API_TOKEN" \
  http://127.0.0.1:18102/live.mp3
```

The same command with `/live.flac` plays the FLAC stream (`mpv` decodes FLAC through `ffmpeg`).

Trigger actions from window-manager keybindings (Hyprland / Sway / i3):

```bash
curl -s -X POST http://127.0.0.1:18102/v1/control \
  -H "Authorization: Bearer $TONEARM_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"action":"next"}'
```

## ESP32 internet radio receivers

Microcontrollers like ESP32 (`ESP32-audioI2S`) cannot run Widevine or MusicKit JS, but they decode plain HTTP MP3 streams directly. Point the receiver at `http://<lan-ip>:18102/live.mp3?token=<token>` and map physical buttons or rotary encoders to `POST /v1/play` and `POST /v1/control`.

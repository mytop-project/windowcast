# windowcast-ffmpeg API

GPU H.264 encoders (NVENC, VA-API, AMF) through an FFmpeg loaded at run
time. Compare against this before changing the crate; a change here is a
change for every caller (today: `agent-linux::encode`).

## Build

- Built with FFmpeg support (`built_in()` is true) when headers are found:
  `WINDOWCAST_FFMPEG_INCLUDES` (one folder per FFmpeg release, from
  `packaging/linux/ffmpeg-headers.sh`), else `WINDOWCAST_FFMPEG_INCLUDE`,
  else pkg-config's libavcodec. Without headers, or off Linux, the same API
  exists and every call that would load FFmpeg returns an error.
- FFmpeg is never linked. It is opened with `libloading` when first asked
  for, so a program using this crate starts on a machine without it.
- Accepted at run time: FFmpeg 4.4 to 8 (libavcodec 58 to 62), newest the
  machine has first. Any other version is refused with both versions named.

## Types

| Item | Contract |
|---|---|
| `enum Source { Auto, System, Bundled, Folder(PathBuf) }` | Which FFmpeg to load. `Auto`: the system's, then the bundled one. `parse(&str)` takes `auto` (or empty), `system`, `bundled`, or a folder; `name()` gives the same text back. |
| `enum Backend { Nvenc, Vaapi, Amf }` | `ALL` in the order `auto` tries them; `name()` is the host option (`nvenc`, `vaapi`, `amf`), `parse` its inverse; `codec()` is FFmpeg's encoder name. |
| `struct Settings { width, height, fps, bitrate }` | What an encoder opens for. Width and height even (4:2:0); bitrate in bits per second. |
| `fn built_in() -> bool` | Whether this build has FFmpeg support at all. |
| `fn bundled_dirs() -> Vec<PathBuf>` | Where `Bundled` looks: `ffmpeg/` beside the program, then `../lib/windowcast/ffmpeg`. No FFmpeg ships with windowcast yet. |
| `fn load(&Source) -> Result<Arc<Library>, String>` | Loads FFmpeg. The first library loaded serves the rest of the process. The error says why (not found, which version was refused). |
| `Library::describe() -> String` | Where it came from and its versions, for status lines. |
| `Encoder::open(Arc<Library>, Backend, Settings) -> Result<Encoder, String>` | Opens one hardware encoder with streaming options: constrained baseline, no B-frames, a keyframe every two seconds, one frame in flight. An error names the encoder and FFmpeg's reason. Opening is not proof that pictures encode; callers probe with a picture. |
| `Encoder::encode(keyframe, fill) -> Result<Option<Vec<u8>>, String>` | `fill(y, y_stride, uv, uv_stride)` writes one NV12 picture into FFmpeg's frame; returns one Annex B access unit, `None` while the encoder holds the picture back, or an error. `keyframe` forces an IDR. |
| `Encoder::settings()`, `Encoder::describe()` | What it was opened with; which encoder and FFmpeg, for status lines. |

## Not in scope

H.265 and AV1, hardware decoding, zero-copy (GPU-resident) input, and
shipping an FFmpeg with the packages.

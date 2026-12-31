//! A window's sound as ScreenCaptureKit hands it over (32-bit float, one
//! plane per channel, at the rate the stream asked for) turned into what
//! host-core encodes: 48 kHz interleaved stereo 16-bit samples. Plain
//! code over bytes, so it is tested on every system.

use windowcast_host::audio::{CHANNELS, RATE};

/// `kAudioFormatFlagIsFloat`.
pub const FLAG_FLOAT: u32 = 1 << 0;
/// `kAudioFormatFlagIsNonInterleaved`: one plane per channel.
pub const FLAG_NON_INTERLEAVED: u32 = 1 << 5;
/// `kAudioFormatLinearPCM` ('lpcm').
pub const FORMAT_LINEAR_PCM: u32 = 0x6c70_636d;

/// The parts of an `AudioStreamBasicDescription` the conversion needs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub format: u32,
    pub sample_rate: f64,
    pub flags: u32,
    pub channels: u32,
    pub bits: u32,
}

/// Converts `frames` frames held in `bytes` (laid out as `layout` says,
/// planes one after the other when they are separate) to interleaved
/// stereo 16-bit at 48 kHz. Mono is played on both sides; channels past
/// the second are dropped.
pub fn to_stereo_i16(bytes: &[u8], frames: usize, layout: Layout) -> Result<Vec<i16>, String> {
    if layout.format != FORMAT_LINEAR_PCM {
        return Err(format!(
            "sound in format {:#x}, not linear PCM",
            layout.format
        ));
    }
    let float = layout.flags & FLAG_FLOAT != 0;
    let width = match (float, layout.bits) {
        (true, 32) => 4,
        (false, 16) => 2,
        (float, bits) => {
            return Err(format!(
                "{bits}-bit {} sound is not handled",
                if float { "float" } else { "integer" }
            ))
        }
    };
    let channels = layout.channels as usize;
    if channels == 0 {
        return Err("sound with no channels".into());
    }
    let needed = frames
        .checked_mul(channels)
        .and_then(|n| n.checked_mul(width))
        .ok_or("sound buffer size overflows")?;
    if bytes.len() < needed {
        return Err(format!(
            "sound buffer holds {} bytes, {needed} expected",
            bytes.len()
        ));
    }
    let planar = layout.flags & FLAG_NON_INTERLEAVED != 0;
    let sample = |frame: usize, channel: usize| -> f32 {
        let index = if planar {
            channel * frames + frame
        } else {
            frame * channels + channel
        };
        let at = index * width;
        if float {
            f32::from_ne_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
        } else {
            f32::from(i16::from_ne_bytes(
                bytes[at..at + 2].try_into().expect("two bytes"),
            )) / 32_768.0
        }
    };
    let right = usize::from(channels > 1);
    let mut stereo = Vec::with_capacity(frames * CHANNELS);
    for frame in 0..frames {
        stereo.push(sample(frame, 0));
        stereo.push(sample(frame, right));
    }
    let stereo = resample(&stereo, layout.sample_rate);
    Ok(stereo.into_iter().map(to_i16).collect())
}

fn to_i16(sample: f32) -> i16 {
    if sample.is_nan() {
        return 0;
    }
    (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16
}

/// Interleaved stereo at `rate` to 48 kHz, linearly. The stream asks
/// for 48 kHz, so this only runs if the system gave another rate.
fn resample(stereo: &[f32], rate: f64) -> Vec<f32> {
    let target = f64::from(RATE);
    if !(rate.is_finite() && rate > 0.0) || (rate - target).abs() < 0.5 {
        return stereo.to_vec();
    }
    let frames = stereo.len() / CHANNELS;
    if frames == 0 {
        return Vec::new();
    }
    let out_frames = ((frames as f64) * target / rate).round() as usize;
    let step = rate / target;
    let mut out = Vec::with_capacity(out_frames * CHANNELS);
    for i in 0..out_frames {
        let position = i as f64 * step;
        let index = (position as usize).min(frames - 1);
        let next = (index + 1).min(frames - 1);
        let fraction = (position - index as f64) as f32;
        for channel in 0..CHANNELS {
            let a = stereo[index * CHANNELS + channel];
            let b = stereo[next * CHANNELS + channel];
            out.push(a + (b - a) * fraction);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floats(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_ne_bytes()).collect()
    }

    fn layout(flags: u32, channels: u32, bits: u32) -> Layout {
        Layout {
            format: FORMAT_LINEAR_PCM,
            sample_rate: 48_000.0,
            flags,
            channels,
            bits,
        }
    }

    #[test]
    fn planar_float_stereo_is_interleaved() {
        // Left plane then right plane, as ScreenCaptureKit delivers it.
        let bytes = floats(&[0.0, 0.5, 1.0, -0.5, -1.0, 0.25]);
        let out =
            to_stereo_i16(&bytes, 3, layout(FLAG_FLOAT | FLAG_NON_INTERLEAVED, 2, 32)).unwrap();
        assert_eq!(out, vec![0, -16384, 16384, -32767, 32767, 8192]);
    }

    #[test]
    fn interleaved_float_stereo_is_kept_in_order() {
        let bytes = floats(&[0.5, -0.5, 0.25, -0.25]);
        let out = to_stereo_i16(&bytes, 2, layout(FLAG_FLOAT, 2, 32)).unwrap();
        assert_eq!(out, vec![16384, -16384, 8192, -8192]);
    }

    #[test]
    fn mono_plays_on_both_sides_and_extra_channels_are_dropped() {
        let mono = to_stereo_i16(&floats(&[0.5, -1.0]), 2, layout(FLAG_FLOAT, 1, 32)).unwrap();
        assert_eq!(mono, vec![16384, 16384, -32767, -32767]);
        let surround = floats(&[0.1, 0.2, 0.9, 0.9]);
        let out = to_stereo_i16(&surround, 1, layout(FLAG_FLOAT, 4, 32)).unwrap();
        assert_eq!(out, vec![3277, 6553]);
    }

    #[test]
    fn sixteen_bit_integers_pass_through() {
        let bytes: Vec<u8> = [1000i16, -1000, i16::MAX, i16::MIN]
            .iter()
            .flat_map(|v| v.to_ne_bytes())
            .collect();
        let out = to_stereo_i16(&bytes, 2, layout(0, 2, 16)).unwrap();
        assert_eq!(out, vec![1000, -1000, 32766, -32767]);
    }

    #[test]
    fn out_of_range_and_nan_samples_are_clamped() {
        let bytes = floats(&[3.0, f32::NAN]);
        let out = to_stereo_i16(&bytes, 1, layout(FLAG_FLOAT, 2, 32)).unwrap();
        assert_eq!(out, vec![32767, 0]);
    }

    #[test]
    fn short_or_unknown_buffers_are_refused_not_read_past() {
        let bytes = floats(&[0.0; 3]);
        assert!(to_stereo_i16(&bytes, 2, layout(FLAG_FLOAT, 2, 32)).is_err());
        assert!(to_stereo_i16(&bytes, 1, layout(FLAG_FLOAT, 2, 64)).is_err());
        assert!(to_stereo_i16(&bytes, 1, layout(FLAG_FLOAT, 0, 32)).is_err());
        let aac = Layout {
            format: 0x6161_6320,
            ..layout(FLAG_FLOAT, 2, 32)
        };
        assert!(to_stereo_i16(&bytes, 1, aac).is_err());
        assert!(to_stereo_i16(&bytes, usize::MAX, layout(FLAG_FLOAT, 2, 32)).is_err());
    }

    #[test]
    fn another_rate_is_brought_to_48_khz() {
        let frames = 441;
        let values: Vec<f32> = (0..frames * 2).map(|_| 0.5).collect();
        let bytes = floats(&values);
        let mut at_44k = layout(FLAG_FLOAT, 2, 32);
        at_44k.sample_rate = 44_100.0;
        let out = to_stereo_i16(&bytes, frames, at_44k).unwrap();
        assert_eq!(out.len(), 480 * 2);
        assert!(out.iter().all(|&s| s == 16384));
    }
}

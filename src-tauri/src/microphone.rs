//! Native microphone capture for dictation.
//!
//! The Python STT daemon expects little-endian float32 mono PCM. CoreAudio
//! commonly supplies other sample formats and multiple channels, so the cpal
//! adapter normalizes both before handing a chunk to the session thread.

use std::sync::mpsc::Sender;

#[derive(Clone, Debug, PartialEq)]
pub struct AudioChunk {
    pub pcm: Vec<u8>,
    pub sample_rate: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CaptureEvent {
    Audio(AudioChunk),
    Error(String),
}

/// Keeps the cpal input stream alive for the duration of a dictation.
pub struct Microphone {
    #[cfg(target_os = "macos")]
    _stream: cpal::Stream,
}

impl Microphone {
    pub fn start(sender: Sender<CaptureEvent>) -> Result<Self, String> {
        start_native(sender)
    }
}

pub fn check_available() -> Result<(), String> {
    check_available_native()
}

#[cfg(target_os = "macos")]
fn start_native(sender: Sender<CaptureEvent>) -> Result<Microphone, String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| "No microphone input is available.".to_string())?;
    let supported = device
        .default_input_config()
        .map_err(|error| format!("Could not start the microphone: {error}"))?;
    let channels = usize::from(supported.channels());
    let sample_rate = supported.sample_rate().0;
    let sample_format = supported.sample_format();
    if channels == 0 || sample_rate == 0 || !supported_sample_format(sample_format) {
        return Err(format!(
            "The microphone input format is not supported: {sample_format}"
        ));
    }
    let config: cpal::StreamConfig = supported.into();
    let audio_sender = sender.clone();
    let error_sender = sender;
    let stream = device
        .build_input_stream_raw(
            &config,
            sample_format,
            move |data, _| {
                if let Some(chunk) = decode_chunk(data, channels, sample_rate) {
                    let _ = audio_sender.send(CaptureEvent::Audio(chunk));
                }
            },
            move |error| {
                let _ = error_sender.send(CaptureEvent::Error(format!(
                    "Microphone capture failed: {error}"
                )));
            },
            None,
        )
        .map_err(|error| format!("Could not start the microphone: {error}"))?;
    stream
        .play()
        .map_err(|error| format!("Could not start the microphone: {error}"))?;
    Ok(Microphone { _stream: stream })
}

/// Whether the user has refused microphone access. macOS would otherwise hand
/// over silence, which looks like a recording with no speech in it.
#[cfg(target_os = "macos")]
fn access_refused() -> bool {
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    #[link(name = "AVFoundation", kind = "framework")]
    extern "C" {}
    const RESTRICTED: isize = 1;
    const DENIED: isize = 2;

    // The value of AVMediaTypeAudio.
    let audio = NSString::from_str("soun");
    // SAFETY: the class is linked above, and the method takes one NSString and
    // returns an NSInteger enum.
    let status: isize =
        unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: &*audio] };
    matches!(status, RESTRICTED | DENIED)
}

/// Check the input device. The first time, macOS asks for microphone access
/// here and this waits for the answer, so never call it on the main thread.
#[cfg(target_os = "macos")]
fn check_available_native() -> Result<(), String> {
    use cpal::traits::{DeviceTrait, HostTrait};

    const REFUSED: &str = "Quoth can’t use the microphone. Allow it in System Settings → Privacy & Security → Microphone.";
    if access_refused() {
        return Err(REFUSED.into());
    }
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| "No microphone input is available.".to_string())?;
    let supported = device
        .default_input_config()
        .map_err(|error| format!("Microphone is unavailable: {error}"))?;
    if supported.channels() == 0 || supported.sample_rate().0 == 0 {
        return Err("The default microphone has no input channels.".into());
    }
    if !supported_sample_format(supported.sample_format()) {
        return Err(format!(
            "The microphone input format is not supported: {}",
            supported.sample_format()
        ));
    }
    // The answer may just have been no.
    if access_refused() {
        return Err(REFUSED.into());
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn start_native(_sender: Sender<CaptureEvent>) -> Result<Microphone, String> {
    Err("Native microphone capture is only available on macOS.".into())
}

#[cfg(not(target_os = "macos"))]
fn check_available_native() -> Result<(), String> {
    Err("Native microphone capture is only available on macOS.".into())
}

#[cfg(target_os = "macos")]
fn supported_sample_format(format: cpal::SampleFormat) -> bool {
    use cpal::SampleFormat;
    matches!(
        format,
        SampleFormat::I8
            | SampleFormat::I16
            | SampleFormat::I32
            | SampleFormat::I64
            | SampleFormat::U8
            | SampleFormat::U16
            | SampleFormat::U32
            | SampleFormat::U64
            | SampleFormat::F32
            | SampleFormat::F64
    )
}

#[cfg(target_os = "macos")]
fn decode_chunk(data: &cpal::Data, channels: usize, sample_rate: u32) -> Option<AudioChunk> {
    use cpal::SampleFormat;

    macro_rules! decode {
        ($sample:ty, $convert:expr) => {
            if let Some(samples) = data.as_slice::<$sample>() {
                let convert: fn($sample) -> f32 = $convert;
                return encode_mono(samples, channels, sample_rate, convert);
            } else {
                None
            }
        };
    }

    match data.sample_format() {
        SampleFormat::I8 => decode!(i8, |sample| sample as f32 / 128.0),
        SampleFormat::I16 => decode!(i16, |sample| sample as f32 / 32_768.0),
        SampleFormat::I32 => decode!(i32, |sample| sample as f32 / 2_147_483_648.0),
        SampleFormat::I64 => decode!(i64, |sample| sample as f32 / 9_223_372_036_854_775_808.0),
        SampleFormat::U8 => decode!(u8, |sample| (sample as f32 - 128.0) / 128.0),
        SampleFormat::U16 => decode!(u16, |sample| (sample as f32 - 32_768.0) / 32_768.0),
        SampleFormat::U32 => decode!(u32, |sample| {
            (sample as f64 - 2_147_483_648.0) as f32 / 2_147_483_648.0
        }),
        SampleFormat::U64 => decode!(u64, |sample| {
            (sample as f64 - 9_223_372_036_854_775_808.0) as f32 / 9_223_372_036_854_775_808.0
        }),
        SampleFormat::F32 => decode!(f32, |sample| sample),
        SampleFormat::F64 => decode!(f64, |sample| sample as f32),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn encode_mono<T: Copy>(
    samples: &[T],
    channels: usize,
    sample_rate: u32,
    convert: impl Fn(T) -> f32,
) -> Option<AudioChunk> {
    if channels == 0 || samples.is_empty() {
        return None;
    }
    let frames = samples.len() / channels;
    if frames == 0 {
        return None;
    }
    let mut pcm = Vec::with_capacity(frames * std::mem::size_of::<f32>());
    for frame in samples.chunks_exact(channels) {
        let sum = frame.iter().copied().map(&convert).sum::<f32>();
        let mono = sum / channels as f32;
        pcm.extend_from_slice(&mono.to_le_bytes());
    }
    Some(AudioChunk { pcm, sample_rate })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn stereo_float_samples_are_averaged_to_little_endian_mono() {
        let chunk = encode_mono(&[1.0_f32, -1.0, 0.5, 0.5], 2, 48_000, |sample| sample)
            .expect("audio chunk");
        assert_eq!(chunk.sample_rate, 48_000);
        let samples: Vec<f32> = chunk
            .pcm
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes(bytes.try_into().expect("four bytes")))
            .collect();
        assert_eq!(samples, vec![0.0, 0.5]);
    }
}

//! Turns voice messages (Opus in an Ogg file) into a WAV file in memory, which Windows can play.

use opus_pure::{MAX_PACKET_SAMPLES, OggOpusReader, Trim};

/// Plenty for speech and half the memory of the original rate.
const RATE: i32 = 24_000;
/// Two hours. The sender decides how long the sound is, not how much memory we have.
const MAX_SAMPLES: usize = RATE as usize * 7200;

pub struct Sound {
    /// Private, so that it is always valid: Windows crashes the app if it isn't.
    wav: Vec<u8>,
    pub seconds: f32,
}

impl Sound {
    pub fn new(samples: &[i16], channels: usize) -> Self {
        let (rate, frame, bytes) = (RATE as u32, channels as u32 * 2, samples.len() as u32 * 2);
        let mut wav = Vec::with_capacity(44 + bytes as usize);
        wav.extend(b"RIFF");
        wav.extend((36 + bytes).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes()); // plain samples
        wav.extend((channels as u16).to_le_bytes());
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * frame).to_le_bytes());
        wav.extend((frame as u16).to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(bytes.to_le_bytes());
        wav.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        let seconds = samples.len() as f32 / (RATE as usize * channels) as f32;
        Sound { wav, seconds }
    }

    pub fn into_wav(self) -> Vec<u8> {
        self.wav
    }
}

pub fn decode(ogg: &[u8]) -> Result<Sound, Box<dyn std::error::Error + Send + Sync>> {
    let mut reader = OggOpusReader::new(ogg)?;
    let channels = reader.head().channel_count as usize;
    let mut decoder = reader.head().decoder(RATE)?;
    let mut trim = Trim::new(reader.head(), RATE, channels)?;
    let mut block = vec![0; MAX_PACKET_SAMPLES * channels];
    let mut samples: Vec<i16> = Vec::new();
    for packet in reader.packets() {
        let packet = packet?;
        let count = decoder.decode_s16(&packet.data, MAX_PACKET_SAMPLES, &mut block)?;
        samples.extend(trim.keep(&packet, &block[..count * channels]));
        if samples.len() > MAX_SAMPLES * channels {
            return Err("too long".into());
        }
    }
    Ok(Sound::new(&samples, channels))
}

#[cfg(test)]
pub fn tone(seconds: usize) -> Vec<u8> {
    let wave = |i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.3;
    let samples: Vec<f32> = (0..48_000 * seconds).map(wave).collect();
    let mut encoder = opus_pure::OpusEncoder::new(48_000, 1, opus_pure::Application::Voip).unwrap();
    encoder.encode_ogg(&samples, Vec::new()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_survives() {
        let sound = decode(&tone(2)).unwrap();
        assert!((sound.seconds - 2.0).abs() < 0.01, "{}", sound.seconds);
        assert_eq!(sound.wav.len(), 44 + 2 * 24_000 * 2);
        let samples = sound.wav[44..].chunks(2);
        let samples: Vec<i16> = samples.map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        // 440 full waves a second cross zero 880 times.
        let crossings = samples
            .windows(2)
            .filter(|w| (w[0] < 0) != (w[1] < 0))
            .count();
        assert!((1740..1780).contains(&crossings), "{crossings}");
        assert!(samples.iter().max() > Some(&7000));
    }

    /// Strangers send these files, and a panic would end the app.
    #[test]
    fn broken_files_are_only_errors() {
        let good = tone(1);
        assert!(decode(b"").is_err() && decode(b"OggS").is_err() && decode(&[0xff; 500]).is_err());
        for i in 0..400 {
            let _ = decode(&good[..good.len() * i / 400]);
            let mut bad = good.clone();
            let at = (i * 7919) % bad.len();
            bad[at] ^= (i % 255 + 1) as u8;
            let _ = decode(&bad);
        }
    }
}

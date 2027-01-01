use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::mpsc;
use rusty_mp3::{Mp3Encoder, Mp3EncoderConfig};

pub struct AudioFinalizer;

impl AudioFinalizer {
    /// Mixes two 48kHz 16-bit stereo PCM streams with sample-accurate game time offset
    /// and encodes directly to an MP3 file in pure Rust without FFmpeg.
    pub fn finalize_to_mp3(
        discord_pcm: &[u8],
        mic_pcm: &[u8],
        sample_rate: u32,
        channels: u16,
        first_game_time: f64,
        output_path: &Path,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let bytes_per_sample = 2usize; // 16-bit PCM

        // Parse samples as signed 16-bit integers
        let parse_samples = |raw: &[u8]| -> Vec<i16> {
            raw.chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect()
        };

        let mut discord_samples = parse_samples(discord_pcm);
        let mut mic_samples = parse_samples(mic_pcm);

        // Account for match clock offset
        if first_game_time > 0.0 {
            // Match started after 00:00: prepend silence
            let silence_frames = (first_game_time * sample_rate as f64) as usize;
            let silence_samples = silence_frames * (channels as usize);
            let mut prepended = vec![0i16; silence_samples];
            prepended.extend(discord_samples);
            discord_samples = prepended;

            let mut prepended_mic = vec![0i16; silence_samples];
            prepended_mic.extend(mic_samples);
            mic_samples = prepended_mic;
        } else if first_game_time < 0.0 {
            // Match recorded before 00:00 (countdown): trim pre-game audio
            let trim_frames = (first_game_time.abs() * sample_rate as f64) as usize;
            let trim_samples = trim_frames * (channels as usize);
            if discord_samples.len() > trim_samples {
                discord_samples = discord_samples[trim_samples..].to_vec();
            } else {
                discord_samples.clear();
            }
            if mic_samples.len() > trim_samples {
                mic_samples = mic_samples[trim_samples..].to_vec();
            } else {
                mic_samples.clear();
            }
        }

        // Mix both streams (sample-by-sample with clamping)
        let total_samples = discord_samples.len().max(mic_samples.len());
        let mut mixed_s16le: Vec<u8> = Vec::with_capacity(total_samples * bytes_per_sample);

        for i in 0..total_samples {
            let s_disc = discord_samples.get(i).copied().unwrap_or(0) as i32;
            let s_mic = mic_samples.get(i).copied().unwrap_or(0) as i32;
            let mixed = (s_disc + s_mic).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            mixed_s16le.extend_from_slice(&mixed.to_le_bytes());
        }

        // Configure pure-Rust MP3 encoder
        let mut config = Mp3EncoderConfig::default();
        config.bitrate_kbps = 160;

        let mut encoder = Mp3Encoder::new(config);
        let _ = encoder.push_pcm_s16le(&mixed_s16le, channels, sample_rate);

        let mut out_file = File::create(output_path)?;

        // Pull encoded MP3 packets
        while let Ok(packet) = encoder.next_packet() {
            if packet.is_empty() {
                break;
            }
            out_file.write_all(&packet)?;
        }

        encoder.finish();

        while let Ok(packet) = encoder.next_packet() {
            if packet.is_empty() {
                break;
            }
            out_file.write_all(&packet)?;
        }

        if let Some(tag_frame) = encoder.lame_tag_frame() {
            out_file.seek(SeekFrom::Start(0))?;
            out_file.write_all(tag_frame)?;
        }

        out_file.flush()?;
        Ok(())
    }

    /// Streams and mixes two raw PCM audio files from disk using a pipelined reader/mixer
    /// thread and a single continuous `Mp3Encoder` stream with buffered I/O (zero concatenated
    /// stream headers, 100% seek-safe for Rodio/Symphonia, and bounded RAM).
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn finalize_from_files(
        discord_path: &Path,
        mic_path: &Path,
        sample_rate: u32,
        channels: u16,
        first_game_time: f64,
        output_path: &Path,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        const CHUNK_BYTES: usize = 262_144; // 256 KB per pipeline block (~1.36s @ 48kHz stereo)

        let result = (|| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let mut disc_reader = BufReader::with_capacity(1024 * 1024, File::open(discord_path)?);
            let mut mic_reader = BufReader::with_capacity(1024 * 1024, File::open(mic_path)?);
            let mut out_file = BufWriter::with_capacity(512 * 1024, File::create(output_path)?);

            let bytes_per_frame = (channels as usize) * 2;
            let mut silence_remaining_bytes: usize = if first_game_time > 0.0 {
                let silence_frames = (first_game_time * sample_rate as f64).round() as usize;
                silence_frames * bytes_per_frame
            } else {
                0
            };

            if first_game_time < 0.0 {
                let trim_frames = (first_game_time.abs() * sample_rate as f64).round() as u64;
                let trim_bytes = trim_frames * bytes_per_frame as u64;
                let disc_len = disc_reader.get_ref().metadata().map(|m| m.len()).unwrap_or(0);
                let mic_len = mic_reader.get_ref().metadata().map(|m| m.len()).unwrap_or(0);
                let _ = disc_reader.seek(SeekFrom::Start(trim_bytes.min(disc_len)));
                let _ = mic_reader.seek(SeekFrom::Start(trim_bytes.min(mic_len)));
            }

            let read_exact_or_eof = |reader: &mut BufReader<File>, buf: &mut [u8]| -> std::io::Result<usize> {
                let mut total = 0;
                while total < buf.len() {
                    match reader.read(&mut buf[total..]) {
                        Ok(0) => break,
                        Ok(n) => total += n,
                        Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    }
                }
                total -= total % 2;
                Ok(total)
            };

            let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(8);
            let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(8);
            let mut producer_err: Option<std::io::Error> = None;

            let mut encode_err: Option<std::io::Error> = None;
            std::thread::scope(|scope| {
                let err_slot = &mut producer_err;
                scope.spawn(move || {
                    while silence_remaining_bytes > 0 {
                        let s_bytes = silence_remaining_bytes.min(CHUNK_BYTES);
                        let mut silence_buf = recycle_rx
                            .try_recv()
                            .unwrap_or_else(|_| Vec::with_capacity(CHUNK_BYTES));
                        silence_buf.clear();
                        silence_buf.resize(s_bytes, 0);
                        if tx.send(silence_buf).is_err() {
                            return;
                        }
                        silence_remaining_bytes -= s_bytes;
                    }

                    let mut disc_buf = vec![0u8; CHUNK_BYTES];
                    let mut mic_buf = vec![0u8; CHUNK_BYTES];

                    loop {
                        let n_disc = match read_exact_or_eof(&mut disc_reader, &mut disc_buf) {
                            Ok(n) => n,
                            Err(e) => {
                                *err_slot = Some(e);
                                return;
                            }
                        };
                        let n_mic = match read_exact_or_eof(&mut mic_reader, &mut mic_buf) {
                            Ok(n) => n,
                            Err(e) => {
                                *err_slot = Some(e);
                                return;
                            }
                        };
                        if n_disc == 0 && n_mic == 0 {
                            break;
                        }

                        let min_bytes = n_disc.min(n_mic);
                        let max_bytes = n_disc.max(n_mic);
                        let mut mixed_buf = recycle_rx
                            .try_recv()
                            .unwrap_or_else(|_| Vec::with_capacity(CHUNK_BYTES));
                        mixed_buf.resize(max_bytes, 0);

                        for ((dc, mc), out) in disc_buf[..min_bytes]
                            .chunks_exact(2)
                            .zip(mic_buf[..min_bytes].chunks_exact(2))
                            .zip(mixed_buf[..min_bytes].chunks_exact_mut(2))
                        {
                            let d = i16::from_le_bytes([dc[0], dc[1]]);
                            let m = i16::from_le_bytes([mc[0], mc[1]]);
                            out.copy_from_slice(&d.saturating_add(m).to_le_bytes());
                        }

                        if n_disc > min_bytes {
                            mixed_buf[min_bytes..n_disc]
                                .copy_from_slice(&disc_buf[min_bytes..n_disc]);
                        } else if n_mic > min_bytes {
                            mixed_buf[min_bytes..n_mic]
                                .copy_from_slice(&mic_buf[min_bytes..n_mic]);
                        }

                        if tx.send(mixed_buf).is_err() {
                            return;
                        }
                    }
                    drop(tx);
                });

                // Single continuous Mp3Encoder stream on main thread
                let mut config = Mp3EncoderConfig::default();
                config.bitrate_kbps = 160;
                let mut encoder = Mp3Encoder::new(config);

                for pcm_block in rx {
                    for sub in pcm_block.chunks(16384) {
                        let _ = encoder.push_pcm_s16le(sub, channels, sample_rate);
                        while let Ok(packet) = encoder.next_packet() {
                            if packet.is_empty() {
                                break;
                            }
                            if let Err(e) = out_file.write_all(&packet) {
                                encode_err = Some(e);
                                return;
                            }
                        }
                    }
                    let _ = recycle_tx.try_send(pcm_block);
                }

                encoder.finish();
                while let Ok(packet) = encoder.next_packet() {
                    if packet.is_empty() {
                        break;
                    }
                    if let Err(e) = out_file.write_all(&packet) {
                        encode_err = Some(e);
                        return;
                    }
                }

                if let Some(tag_frame) = encoder.lame_tag_frame() {
                    if let Err(e) = out_file
                        .flush()
                        .and_then(|()| out_file.seek(SeekFrom::Start(0)))
                        .and_then(|_| out_file.write_all(tag_frame))
                    {
                        encode_err = Some(e);
                        return;
                    }
                }
            });

            if let Some(e) = producer_err {
                return Err(Box::new(e));
            }
            if let Some(e) = encode_err {
                return Err(Box::new(e));
            }
            out_file.flush()?;

            Ok(())
        })();

        // Always clean up temp files from disk
        let _ = std::fs::remove_file(discord_path);
        let _ = std::fs::remove_file(mic_path);

        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_finalize_creates_valid_mp3() {
        let temp_dir = std::env::temp_dir();
        let out_path = temp_dir.join("test_output.mp3");

        // 1 second of 48kHz stereo 16-bit PCM (48000 * 2 channels * 2 bytes = 192000 bytes)
        let mut pcm = vec![0u8; 48000 * 4];
        // Generate a 440Hz sine wave tone
        for i in 0..48000 {
            let t = i as f64 / 48000.0;
            let sample = (f64::sin(2.0 * std::f64::consts::PI * 440.0 * t) * 10000.0) as i16;
            let bytes = sample.to_le_bytes();
            pcm[i * 4] = bytes[0];
            pcm[i * 4 + 1] = bytes[1];
            pcm[i * 4 + 2] = bytes[0];
            pcm[i * 4 + 3] = bytes[1];
        }

        let res = AudioFinalizer::finalize_to_mp3(
            &pcm,
            &pcm,
            48000,
            2,
            0.0,
            &out_path,
        );

        assert!(res.is_ok(), "Encoding failed: {:?}", res.err());
        assert!(out_path.exists(), "MP3 file was not created");
        let size = std::fs::metadata(&out_path).unwrap().len();
        assert!(size > 5000, "MP3 file is too small: {} bytes", size);
        let _ = std::fs::remove_file(out_path);
    }

    #[test]
    fn test_finalize_from_files_creates_valid_mp3() {
        let temp_dir = std::env::temp_dir();
        let loop_raw = temp_dir.join("test_loop_stream.raw");
        let mic_raw = temp_dir.join("test_mic_stream.raw");
        let out_mp3 = temp_dir.join("test_file_output.mp3");

        // 1 second 48kHz stereo 16-bit PCM (48000 * 2 channels * 2 bytes = 192000 bytes)
        let mut pcm = vec![0u8; 48000 * 4];
        for i in 0..48000 {
            let t = i as f64 / 48000.0;
            let sample = (f64::sin(2.0 * std::f64::consts::PI * 440.0 * t) * 8000.0) as i16;
            let bytes = sample.to_le_bytes();
            pcm[i * 4] = bytes[0];
            pcm[i * 4 + 1] = bytes[1];
            pcm[i * 4 + 2] = bytes[0];
            pcm[i * 4 + 3] = bytes[1];
        }

        std::fs::write(&loop_raw, &pcm).unwrap();
        std::fs::write(&mic_raw, &pcm).unwrap();

        let res = AudioFinalizer::finalize_from_files(
            &loop_raw,
            &mic_raw,
            48000,
            2,
            0.25, // 250ms offset: prepends silence
            &out_mp3,
        );

        assert!(res.is_ok(), "Streaming from files failed: {:?}", res.err());
        assert!(out_mp3.exists(), "MP3 output must exist");
        assert!(!loop_raw.exists(), "Temp raw file should be cleaned up");
        assert!(!mic_raw.exists(), "Temp raw file should be cleaned up");

        let size = std::fs::metadata(&out_mp3).unwrap().len();
        assert!(size > 5000, "MP3 file too small: {} bytes", size);
        let _ = std::fs::remove_file(out_mp3);
    }
}

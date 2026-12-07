use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use tracing::{debug, info, warn};
use crate::audio::capture::find_discord_root_pid;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    monitor::Monitor,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
    window::Window,
};

#[derive(Default)]
struct PovAudioBuffer {
    loopback_q: VecDeque<i16>,
    mic_q: VecDeque<i16>,
}

impl PovAudioBuffer {
    const MAX_SAMPLES: usize = 48000 * 2 * 2; // Cap at 2s of 48kHz stereo

    fn push_loopback(&mut self, samples: &[i16]) {
        self.loopback_q.extend(samples.iter().copied());
        if self.loopback_q.len() > Self::MAX_SAMPLES {
            let excess = self.loopback_q.len() - Self::MAX_SAMPLES;
            self.loopback_q.drain(..excess);
        }
    }

    fn push_mic(&mut self, samples: &[i16]) {
        self.mic_q.extend(samples.iter().copied());
        if self.mic_q.len() > Self::MAX_SAMPLES {
            let excess = self.mic_q.len() - Self::MAX_SAMPLES;
            self.mic_q.drain(..excess);
        }
    }

    fn clear(&mut self) {
        self.loopback_q.clear();
        self.mic_q.clear();
    }

    fn loopback_frames_available(&self) -> usize {
        self.loopback_q.len() / 2
    }

    fn drain_mixed_chunk(&mut self, target_frames: usize, out: &mut Vec<u8>) {
        out.clear();
        let target_samples = target_frames * 2;
        out.reserve(target_samples * 2);
        for _ in 0..target_samples {
            let l = self.loopback_q.pop_front().unwrap_or(0) as i32;
            let m = self.mic_q.pop_front().unwrap_or(0) as i32;
            let mixed = (l + m).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            out.extend_from_slice(&mixed.to_le_bytes());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PovCodec {
    Av1,
    Hevc,
    H264,
}

impl PovCodec {
    fn label(self) -> &'static str {
        match self {
            Self::Av1 => "AV1 [GPU]",
            Self::Hevc => "HEVC/H.265 [GPU]",
            Self::H264 => "H.264 High",
        }
    }

    fn subtype(self) -> windows::core::GUID {
        match self {
            Self::Av1 => MFVideoFormat_AV1,
            Self::Hevc => MFVideoFormat_HEVC,
            Self::H264 => MFVideoFormat_H264,
        }
    }
}

unsafe fn has_hardware_encoder(subtype: &windows::core::GUID) -> bool {
    let out_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: *subtype,
    };
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count: u32 = 0;
    let ok = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE,
            None,
            Some(&out_type),
            &mut activates,
            &mut count,
        )
    };
    if !activates.is_null() {
        unsafe {
            let slice = std::slice::from_raw_parts_mut(activates, count as usize);
            for item in slice {
                drop(item.take());
            }
            CoTaskMemFree(Some(activates as *const _));
        }
    }
    ok.is_ok() && count > 0
}

fn ensure_mf_started() {
    static MF_INIT: std::sync::Once = std::sync::Once::new();
    MF_INIT.call_once(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
    });
}

unsafe fn detect_codec_candidates() -> Vec<PovCodec> {
    let mut list = Vec::with_capacity(3);
    if unsafe { has_hardware_encoder(&MFVideoFormat_AV1) } {
        list.push(PovCodec::Av1);
    }
    if unsafe { has_hardware_encoder(&MFVideoFormat_HEVC) } {
        list.push(PovCodec::Hevc);
    }
    list.push(PovCodec::H264);
    list
}

struct MfSinkWriter {
    writer: IMFSinkWriter,
    video_stream: u32,
    audio_stream: u32,
    codec: PovCodec,
    width: u32,
    height: u32,
    target_fps: u32,
    t0_qpc: i64,
    audio_frames_written: u64,
    last_video_ts: i64,
    d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    _dxgi_mgr: IMFDXGIDeviceManager,
}

unsafe impl Send for MfSinkWriter {}

impl MfSinkWriter {
    unsafe fn create(
        output_path: &Path,
        in_width: u32,
        in_height: u32,
        bitrate_mbps: u32,
        target_fps: u32,
        t0_qpc: i64,
        d3d_device: ID3D11Device,
        d3d_context: ID3D11DeviceContext,
    ) -> windows::core::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            ensure_mf_started();
        }

        let candidates = unsafe { detect_codec_candidates() };
        let mut last_err = None;
        for codec in candidates {
            let _ = std::fs::remove_file(output_path);
            match unsafe {
                Self::create_with_codec(
                    output_path,
                    in_width,
                    in_height,
                    bitrate_mbps,
                    target_fps,
                    t0_qpc,
                    d3d_device.clone(),
                    d3d_context.clone(),
                    codec,
                )
            } {
                Ok(sw) => return Ok(sw),
                Err(e) => {
                    warn!("POV {} encoder unavailable ({:?}), trying next fallback...", codec.label(), e);
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| windows::core::Error::from_thread()))
    }

    unsafe fn create_with_codec(
        output_path: &Path,
        in_width: u32,
        in_height: u32,
        bitrate_mbps: u32,
        target_fps: u32,
        t0_qpc: i64,
        d3d_device: ID3D11Device,
        d3d_context: ID3D11DeviceContext,
        codec: PovCodec,
    ) -> windows::core::Result<Self> {
        let fps = if target_fps >= 45 { 60_u64 } else { 30_u64 };
        // Cap output at 1080p (1080p stays native 1:1; >1080p scales down preserving aspect ratio)
        let (out_width, out_height) = if in_height > 1080 {
            let scaled_w = (((in_width as u64 * 1080) / in_height as u64) as u32 & !1).max(2);
            (scaled_w, 1080_u32)
        } else {
            (in_width, in_height)
        };
        let quality_val: u32 = match bitrate_mbps {
            0..=4 => 42,
            5..=6 => 48,
            _ => 55,
        };
        let base_bitrate = (bitrate_mbps.clamp(2, 16) * 300_000).max(1_000_000);
        let avg_bitrate_bps = match codec {
            PovCodec::Av1 => (base_bitrate * 65 / 100).max(750_000),
            PovCodec::Hevc => (base_bitrate * 75 / 100).max(850_000),
            PovCodec::H264 => base_bitrate,
        };
        let gop_size = (fps * 4) as u32; // 4-second GOP (YouTube/Twitch VOD style)

        unsafe {
            if let Ok(mt) = d3d_device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let mut reset_token = 0u32;
            let mut dxgi_mgr: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_mgr)?;
            let dxgi_mgr = dxgi_mgr.ok_or_else(|| windows::core::Error::from_thread())?;
            dxgi_mgr.ResetDevice(&d3d_device, reset_token)?;

            let mut path_utf16: Vec<u16> = output_path.to_string_lossy().encode_utf16().collect();
            path_utf16.push(0);

            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2)?;
            if let Some(ref a) = attrs {
                let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
                let _ = a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &dxgi_mgr);
            }

            let writer: IMFSinkWriter =
                MFCreateSinkWriterFromURL(PCWSTR(path_utf16.as_ptr()), None, attrs.as_ref())?;

            // Stream 0: Auto-selected GPU video output (AV1 -> HEVC -> H.264 High Profile)
            let video_out: IMFMediaType = MFCreateMediaType()?;
            video_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            video_out.SetGUID(&MF_MT_SUBTYPE, &codec.subtype())?;
            if codec == PovCodec::H264 {
                video_out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            }
            video_out.SetUINT32(&MF_MT_AVG_BITRATE, avg_bitrate_bps)?;
            video_out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            video_out.SetUINT64(&MF_MT_FRAME_SIZE, ((out_width as u64) << 32) | (out_height as u64))?;
            video_out.SetUINT64(&MF_MT_FRAME_RATE, (fps << 32) | 1_u64)?;
            video_out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1_u64 << 32) | 1_u64)?;
            let video_stream = writer.AddStream(&video_out)?;

            // Stream 0 input: GPU D3D11 ARGB32 (DXGI B8G8R8A8_UNORM) -> zero CPU readback
            let video_in: IMFMediaType = MFCreateMediaType()?;
            video_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            video_in.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_ARGB32)?;
            video_in.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            video_in.SetUINT64(&MF_MT_FRAME_SIZE, ((in_width as u64) << 32) | (in_height as u64))?;
            video_in.SetUINT64(&MF_MT_FRAME_RATE, (fps << 32) | 1_u64)?;
            video_in.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1_u64 << 32) | 1_u64)?;

            let mut enc_params: Option<IMFAttributes> = None;
            if MFCreateAttributes(&mut enc_params, 6).is_ok() {
                if let Some(ref ep) = enc_params {
                    let _ = ep.SetUINT32(
                        &CODECAPI_AVEncCommonRateControlMode,
                        eAVEncCommonRateControlMode_Quality.0 as u32,
                    );
                    let _ = ep.SetUINT32(&CODECAPI_AVEncCommonQuality, quality_val);
                    let _ = ep.SetUINT32(&CODECAPI_AVEncCommonQualityVsSpeed, 75);
                    if codec == PovCodec::H264 {
                        let _ = ep.SetUINT32(&CODECAPI_AVEncH264CABACEnable, 1);
                    }
                    let _ = ep.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 2);
                    let _ = ep.SetUINT32(&CODECAPI_AVEncMPVGOPSize, gop_size);
                }
            }
            writer.SetInputMediaType(video_stream, &video_in, enc_params.as_ref())?;

            // Stream 1: AAC audio output (48kHz stereo 96 kbps — optimal for voice)
            let audio_out: IMFMediaType = MFCreateMediaType()?;
            audio_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            audio_out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            audio_out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            audio_out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
            audio_out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            audio_out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 12_000)?;
            let audio_stream = writer.AddStream(&audio_out)?;

            // Stream 1 input: 16-bit 48kHz stereo PCM
            let audio_in: IMFMediaType = MFCreateMediaType()?;
            audio_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            audio_in.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            audio_in.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            audio_in.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
            audio_in.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            audio_in.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            audio_in.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192_000)?;
            writer.SetInputMediaType(audio_stream, &audio_in, None)?;

            writer.BeginWriting()?;

            Ok(Self {
                writer,
                video_stream,
                audio_stream,
                codec,
                width: in_width,
                height: in_height,
                target_fps: fps as u32,
                t0_qpc,
                audio_frames_written: 0,
                last_video_ts: -1,
                d3d_device,
                d3d_context,
                _dxgi_mgr: dxgi_mgr,
            })
        }
    }

    unsafe fn write_video_frame_gpu(
        &mut self,
        src_tex: &ID3D11Texture2D,
        frame_qpc: i64,
        paused_qpc_total: i64,
    ) -> windows::core::Result<()> {
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: self.width,
                Height: self.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut copy_tex: Option<ID3D11Texture2D> = None;
            self.d3d_device.CreateTexture2D(&desc, None, Some(&mut copy_tex))?;
            let copy_tex = copy_tex.ok_or_else(|| windows::core::Error::from_thread())?;

            self.d3d_context.CopyResource(&copy_tex, src_tex);

            let buffer: IMFMediaBuffer =
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &copy_tex, 0, false)?;
            if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
                if let Ok(len) = buf2d.GetContiguousLength() {
                    buffer.SetCurrentLength(len)?;
                }
            } else {
                buffer.SetCurrentLength(self.width * self.height * 4)?;
            }

            let sample: IMFSample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;

            let rel_hns = (frame_qpc - self.t0_qpc - paused_qpc_total).max(0);
            let sample_time = rel_hns.max(self.last_video_ts + 1);
            self.last_video_ts = sample_time;
            sample.SetSampleTime(sample_time)?;
            let dur_hns = 10_000_000_i64 / (self.target_fps as i64);
            sample.SetSampleDuration(dur_hns)?;

            self.writer.WriteSample(self.video_stream, &sample)
        }
    }

    unsafe fn write_audio_chunk(&mut self, pcm_bytes: &[u8]) -> windows::core::Result<()> {
        if pcm_bytes.is_empty() {
            return Ok(());
        }
        unsafe {
            let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(pcm_bytes.len() as u32)?;
            let mut dst_ptr: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut dst_ptr, None, None)?;
            std::ptr::copy_nonoverlapping(pcm_bytes.as_ptr(), dst_ptr, pcm_bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(pcm_bytes.len() as u32)?;

            let sample: IMFSample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;

            let frames = (pcm_bytes.len() / 4) as u64;
            let sample_time = ((self.audio_frames_written as i128 * 10_000_000) / 48_000) as i64;
            let sample_dur = ((frames as i128 * 10_000_000) / 48_000) as i64;
            self.audio_frames_written += frames;

            sample.SetSampleTime(sample_time)?;
            sample.SetSampleDuration(sample_dur)?;

            self.writer.WriteSample(self.audio_stream, &sample)
        }
    }

    unsafe fn finalize_and_shutdown(self) -> windows::core::Result<()> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let Self {
                writer,
                _dxgi_mgr,
                d3d_context,
                d3d_device,
                ..
            } = self;
            let res = writer.Finalize();
            drop(writer);
            drop(_dxgi_mgr);
            drop(d3d_context);
            drop(d3d_device);
            CoUninitialize();
            res
        }
    }
}

/// Spawns a standalone WASAPI Discord-only process loopback thread (everything else dead silent),
/// falling back to a silent 20ms heartbeat if Discord isn't running so mic + video stay QPC-locked.
fn spawn_discord_loopback_thread(
    buf: Arc<Mutex<PovAudioBuffer>>,
    stop_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,
    t0_qpc: Arc<AtomicI64>,
    audio_ready: Arc<(Mutex<bool>, Condvar)>,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("PovDiscordLoopback".to_string())
        .spawn(move || {
            let _ = wasapi::initialize_mta();

            let signal_ready = || {
                let (lk, cv) = &*audio_ready;
                if let Ok(mut ready) = lk.lock() {
                    *ready = true;
                }
                cv.notify_all();
            };

            let run_silent_clock = || {
                signal_ready();
                info!("🔇 POV Discord not detected; loopback silent (mic-only + dead-silent background).");
                let silence = vec![0i16; 960 * 2];
                while !stop_flag.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(20));
                    let t0 = t0_qpc.load(Ordering::Acquire);
                    if !pause_flag.load(Ordering::Relaxed) && t0 >= 0 {
                        if let Ok(mut b) = buf.lock() {
                            b.push_loopback(&silence);
                        }
                    }
                }
            };

            let Some(discord_pid) = find_discord_root_pid() else {
                run_silent_clock();
                return;
            };

            let mut audio_client = match wasapi::AudioClient::new_application_loopback_client(discord_pid, true) {
                Ok(c) => c,
                Err(e) => {
                    warn!("POV Discord loopback: client init failed (PID {}): {:?}", discord_pid, e);
                    run_silent_clock();
                    return;
                }
            };

            let desired_format =
                wasapi::WaveFormat::new(32, 32, wasapi::SampleType::Float, 48000, 2, None);
            let stream_mode = wasapi::StreamMode::EventsShared {
                autoconvert: true,
                buffer_duration_hns: 0,
            };

            if let Err(e) = audio_client.initialize_client(
                &desired_format,
                wasapi::Direction::Capture,
                stream_mode,
                None,
            ) {
                warn!("POV Discord loopback: initialize_client failed: {:?}", e);
                run_silent_clock();
                return;
            }

            let h_event = match audio_client.set_get_eventhandle() {
                Ok(h) => h,
                Err(e) => {
                    warn!("POV Discord loopback: set_get_eventhandle failed: {:?}", e);
                    run_silent_clock();
                    return;
                }
            };

            let capture_client = match audio_client.get_audiocaptureclient() {
                Ok(cc) => cc,
                Err(e) => {
                    warn!("POV Discord loopback: get_audiocaptureclient failed: {:?}", e);
                    run_silent_clock();
                    return;
                }
            };

            if let Err(e) = audio_client.start_stream() {
                warn!("POV Discord loopback: start_stream failed: {:?}", e);
                run_silent_clock();
                return;
            }

            signal_ready();
            info!("🎧 POV Discord-only WASAPI loopback active (PID: {}, 48kHz stereo, QPC-locked).", discord_pid);

            let mut sample_queue = VecDeque::new();
            let mut local = Vec::with_capacity(2048);
            let mut aligned_start = false;

            while !stop_flag.load(Ordering::Relaxed) {
                if h_event.wait_for_event(100).is_ok() {
                    let pkt_qpc = match capture_client.read_from_device_to_deque(&mut sample_queue) {
                        Ok(info) => info.timestamp as i64,
                        Err(_) => continue,
                    };
                    let num_frames = sample_queue.len() / 8;
                    if num_frames == 0 {
                        continue;
                    }

                    let aligned_bytes = num_frames * 8;
                    let t0 = t0_qpc.load(Ordering::Acquire);
                    let skip = pause_flag.load(Ordering::Relaxed) || t0 < 0;

                    local.clear();
                    if !skip {
                        if !aligned_start && pkt_qpc > 0 {
                            let pkt_dur_hns = ((num_frames as i128 * 10_000_000) / 48_000) as i64;
                            if pkt_qpc + pkt_dur_hns <= t0 {
                                // Entire packet was before video frame 0
                                sample_queue.drain(..aligned_bytes);
                                continue;
                            }
                            if pkt_qpc < t0 {
                                // Trim leading samples before t0
                                let trim_frames = (((t0 - pkt_qpc) as i128 * 48_000) / 10_000_000) as usize;
                                let keep_frames = num_frames.saturating_sub(trim_frames);
                                if keep_frames == 0 {
                                    sample_queue.drain(..aligned_bytes);
                                    continue;
                                }
                                let slice = &sample_queue.make_contiguous()[trim_frames * 8..aligned_bytes];
                                local.reserve(keep_frames * 2);
                                for chunk in slice.chunks_exact(8) {
                                    let left = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                                    let right = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                                    local.push((left.clamp(-1.0, 1.0) * 32767.0) as i16);
                                    local.push((right.clamp(-1.0, 1.0) * 32767.0) as i16);
                                }
                            } else {
                                // Packet started slightly after t0: prepend exact silence gap
                                let gap_frames = (((pkt_qpc - t0) as i128 * 48_000) / 10_000_000)
                                    .clamp(0, 9600) as usize;
                                local.resize(gap_frames * 2, 0);
                                let slice = &sample_queue.make_contiguous()[..aligned_bytes];
                                local.reserve(num_frames * 2);
                                for chunk in slice.chunks_exact(8) {
                                    let left = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                                    let right = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                                    local.push((left.clamp(-1.0, 1.0) * 32767.0) as i16);
                                    local.push((right.clamp(-1.0, 1.0) * 32767.0) as i16);
                                }
                            }
                            aligned_start = true;
                        } else {
                            local.reserve(num_frames * 2);
                            let slice = &sample_queue.make_contiguous()[..aligned_bytes];
                            for chunk in slice.chunks_exact(8) {
                                let left = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                                let right = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                                local.push((left.clamp(-1.0, 1.0) * 32767.0) as i16);
                                local.push((right.clamp(-1.0, 1.0) * 32767.0) as i16);
                            }
                        }
                    }
                    sample_queue.drain(..aligned_bytes);

                    if !skip && !local.is_empty() {
                        if let Ok(mut b) = buf.lock() {
                            b.push_loopback(&local);
                        }
                    }
                }
            }

            let _ = audio_client.stop_stream();
        })
        .expect("Failed to spawn PovSystemLoopback thread")
}

fn spawn_pov_mic_stream(
    buf: Arc<Mutex<PovAudioBuffer>>,
    pause_flag: Arc<AtomicBool>,
    t0_qpc: Arc<AtomicI64>,
    chosen_mic: Option<&str>,
    discord_muted: Option<Arc<AtomicBool>>,
) -> Option<Stream> {
    let host = cpal::default_host();
    let device = chosen_mic
        .filter(|m| !m.is_empty() && *m != "default")
        .and_then(|target| {
            let target_lower = target.to_lowercase();
            host.input_devices().ok()?.find(|d| {
                d.description()
                    .ok()
                    .map(|desc| {
                        let name_lower = desc.name().to_lowercase();
                        name_lower == target_lower
                            || name_lower.contains(&target_lower)
                            || target_lower.contains(&name_lower)
                    })
                    .unwrap_or(false)
            })
        })
        .or_else(|| host.default_input_device())?;

    let config = device.default_input_config().ok()?;
    let sample_format = config.sample_format();
    let channels = config.channels() as usize;
    let src_rate = config.sample_rate() as f64;
    let step = src_rate / 48000.0;
    let mut acc = 0.0f64;
    let err_fn = |err| debug!("POV mic stream notice: {}", err);
    let mute_sig = discord_muted.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));

    let stream = match sample_format {
        SampleFormat::F32 => {
            let t0 = t0_qpc.clone();
            let mute_f32 = mute_sig.clone();
            let mut local = Vec::with_capacity(2048);
            device.build_input_stream(
                config.into(),
                move |data: &[f32], _| {
                    if pause_flag.load(Ordering::Relaxed) || t0.load(Ordering::Acquire) < 0 {
                        return;
                    }
                    let muted = mute_f32.load(Ordering::Relaxed);
                    local.clear();
                    for frame in data.chunks(channels.max(1)) {
                        acc += 1.0;
                        while acc >= step {
                            acc -= step;
                            if muted {
                                local.push(0i16);
                                local.push(0i16);
                            } else {
                                let left = frame[0];
                                let right = if channels > 1 { frame[1] } else { frame[0] };
                                local.push((left.clamp(-1.0, 1.0) * 32767.0) as i16);
                                local.push((right.clamp(-1.0, 1.0) * 32767.0) as i16);
                            }
                        }
                    }
                    if !local.is_empty() {
                        if let Ok(mut b) = buf.lock() {
                            b.push_mic(&local);
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        SampleFormat::I16 => {
            let t0 = t0_qpc.clone();
            let mute_i16 = mute_sig;
            let mut local = Vec::with_capacity(2048);
            device.build_input_stream(
                config.into(),
                move |data: &[i16], _| {
                    if pause_flag.load(Ordering::Relaxed) || t0.load(Ordering::Acquire) < 0 {
                        return;
                    }
                    let muted = mute_i16.load(Ordering::Relaxed);
                    local.clear();
                    for frame in data.chunks(channels.max(1)) {
                        acc += 1.0;
                        while acc >= step {
                            acc -= step;
                            if muted {
                                local.push(0i16);
                                local.push(0i16);
                            } else {
                                let left = frame[0];
                                let right = if channels > 1 { frame[1] } else { frame[0] };
                                local.push(left);
                                local.push(right);
                            }
                        }
                    }
                    if !local.is_empty() {
                        if let Ok(mut b) = buf.lock() {
                            b.push_mic(&local);
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        _ => return None,
    };

    match stream {
        Ok(s) => if s.play().is_ok() { Some(s) } else { None },
        Err(e) => {
            warn!("Failed to open POV mic stream: {}", e);
            None
        }
    }
}

/// Dedicated audio muxer thread: drains exact 960-frame (20ms) chunks from the
/// QPC-aligned `PovAudioBuffer` as soon as WASAPI delivers them, keeping audio & video
/// locked to the exact same 100ns QPC timeline.
fn spawn_audio_mux_thread(
    sink: Arc<Mutex<Option<MfSinkWriter>>>,
    buf: Arc<Mutex<PovAudioBuffer>>,
    stop_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,
    t0_qpc: Arc<AtomicI64>,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("PovAudioMuxer".to_string())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            while !stop_flag.load(Ordering::Relaxed) && t0_qpc.load(Ordering::Acquire) < 0 {
                std::thread::sleep(Duration::from_millis(2));
            }
            let mut scratch = Vec::with_capacity(960 * 4);
            while !stop_flag.load(Ordering::Relaxed) {
                if pause_flag.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                let avail = buf
                    .lock()
                    .map(|b| b.loopback_frames_available())
                    .unwrap_or(0);
                if avail >= 960 {
                    let chunk_frames = avail.min(4800);
                    if let Ok(mut b) = buf.lock() {
                        b.drain_mixed_chunk(chunk_frames, &mut scratch);
                    }
                    if let Ok(mut guard) = sink.lock() {
                        if let Some(ref mut sw) = *guard {
                            if let Err(e) = unsafe { sw.write_audio_chunk(&scratch) } {
                                warn!("IMFSinkWriter audio write warning: {:?}", e);
                            }
                        }
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
            unsafe {
                CoUninitialize();
            }
        })
        .expect("Failed to spawn PovAudioMuxer thread")
}

struct ScreenCaptureFlags {
    output_path: PathBuf,
    stop_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,
    t0_qpc: Arc<AtomicI64>,
    audio_buf: Arc<Mutex<PovAudioBuffer>>,
    sink: Arc<Mutex<Option<MfSinkWriter>>>,
    bitrate_mbps: u32,
    target_fps: u32,
}

struct PovScreenCapture {
    flags: ScreenCaptureFlags,
    d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    was_paused: bool,
    pause_start_qpc: i64,
    paused_qpc_total: i64,
    last_encoded_qpc: i64,
}

impl GraphicsCaptureApiHandler for PovScreenCapture {
    type Flags = ScreenCaptureFlags;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        // `windows-capture` 2.0.1 exposes `windows` 0.62 COM wrappers while the crate uses `windows` 0.101;
        // both are `#[repr(transparent)]` `IUnknown` pointers with identical ABI and Drop semantics.
        Ok(Self {
            flags: ctx.flags,
            d3d_device: unsafe { std::mem::transmute(ctx.device) },
            d3d_context: unsafe { std::mem::transmute(ctx.device_context) },
            was_paused: false,
            pause_start_qpc: 0,
            paused_qpc_total: 0,
            last_encoded_qpc: 0,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        capture_control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        if self.flags.stop_flag.load(Ordering::Relaxed) {
            capture_control.stop();
            return Ok(());
        }

        let frame_qpc = frame.timestamp().map(|t| t.Duration).unwrap_or(0);
        let is_paused = self.flags.pause_flag.load(Ordering::Relaxed);
        if is_paused {
            if !self.was_paused {
                self.was_paused = true;
                self.pause_start_qpc = frame_qpc;
            }
            return Ok(());
        } else if self.was_paused {
            self.paused_qpc_total += (frame_qpc - self.pause_start_qpc).max(0);
            self.was_paused = false;
            if let Ok(mut b) = self.flags.audio_buf.lock() {
                b.clear();
            }
        }

        // Throttle to target FPS (e.g. 30 or 60 FPS) BEFORE touching GPU copy
        let fps = if self.flags.target_fps >= 45 { 60_i64 } else { 30_i64 };
        let min_interval_hns = (10_000_000_i64 / fps) - 10_000;
        if self.last_encoded_qpc > 0 && (frame_qpc - self.last_encoded_qpc) < min_interval_hns {
            return Ok(());
        }
        self.last_encoded_qpc = frame_qpc;

        let src_w = frame.width();
        let src_h = frame.height();
        let src_tex = frame.as_raw_texture();

        if let Ok(mut guard) = self.flags.sink.lock() {
            if guard.is_none() {
                let w = (src_w & !1).max(2);
                let h = (src_h & !1).max(2);
                match unsafe {
                    MfSinkWriter::create(
                        &self.flags.output_path,
                        w,
                        h,
                        self.flags.bitrate_mbps,
                        fps as u32,
                        frame_qpc,
                        self.d3d_device.clone(),
                        self.d3d_context.clone(),
                    )
                } {
                    Ok(sw) => {
                        info!(
                            "🎥 POV GPU IMFSinkWriter initialized ({}x{} 1080p {} VBR {} FPS + AAC, QPC t0={}) -> {:?}",
                            w,
                            h,
                            sw.codec.label(),
                            fps,
                            frame_qpc,
                            self.flags.output_path
                        );
                        if let Ok(mut b) = self.flags.audio_buf.lock() {
                            b.clear();
                        }
                        self.flags.t0_qpc.store(frame_qpc, Ordering::Release);
                        *guard = Some(sw);
                    }
                    Err(e) => {
                        return Err(format!("Failed to initialize GPU IMFSinkWriter: {:?}", e).into());
                    }
                }
            }

            if let Some(ref mut sw) = *guard {
                let tex_0101: &ID3D11Texture2D = unsafe { std::mem::transmute(src_tex) };
                if let Err(e) = unsafe {
                    sw.write_video_frame_gpu(tex_0101, frame_qpc, self.paused_qpc_total)
                } {
                    warn!("GPU IMFSinkWriter video write warning: {:?}", e);
                }
            }
        }

        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

enum CaptureBackend {
    Window(CaptureControl<PovScreenCapture, Box<dyn std::error::Error + Send + Sync>>),
    Monitor(CaptureControl<PovScreenCapture, Box<dyn std::error::Error + Send + Sync>>),
}

pub struct ScreenRecorderHandle {
    stop_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,
    temp_mp4_path: PathBuf,
    sink: Arc<Mutex<Option<MfSinkWriter>>>,
    control: Option<CaptureBackend>,
    loopback_thread: Option<JoinHandle<()>>,
    mux_thread: Option<JoinHandle<()>>,
    _mic_stream: Option<Stream>,
}

impl ScreenRecorderHandle {
    /// Starts audio streams FIRST, waits until WASAPI audio is live, then starts
    /// WGC screen capture + IMFSinkWriter MP4 muxing on a shared 100ns QPC clock.
    pub fn start(
        pov_dir: &Path,
        pause_flag: Arc<AtomicBool>,
        bitrate_mbps: u32,
        target_fps: u32,
        chosen_mic: Option<&str>,
        discord_muted: Option<Arc<AtomicBool>>,
    ) -> Result<Self, String> {
        let _ = std::fs::create_dir_all(pov_dir);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let temp_mp4_path = pov_dir.join(format!(".tmp_pov_{}.mp4", ts));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let t0_qpc = Arc::new(AtomicI64::new(-1));
        let audio_buf = Arc::new(Mutex::new(PovAudioBuffer::default()));
        let audio_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let sink = Arc::new(Mutex::new(None));

        // 1. Start Discord-only loopback + mic FIRST and wait until loopback is active
        let loopback_thread = Some(spawn_discord_loopback_thread(
            audio_buf.clone(),
            stop_flag.clone(),
            pause_flag.clone(),
            t0_qpc.clone(),
            audio_ready.clone(),
        ));
        let mic_stream = spawn_pov_mic_stream(
            audio_buf.clone(),
            pause_flag.clone(),
            t0_qpc.clone(),
            chosen_mic,
            discord_muted,
        );

        {
            let (lk, cv) = &*audio_ready;
            if let Ok(guard) = lk.lock() {
                if !*guard {
                    let _ = cv.wait_timeout(guard, Duration::from_millis(600));
                }
            }
        }

        let mux_thread = Some(spawn_audio_mux_thread(
            sink.clone(),
            audio_buf.clone(),
            stop_flag.clone(),
            pause_flag.clone(),
            t0_qpc.clone(),
        ));

        // 2. Start WGC video capture
        let fps_val = if target_fps >= 45 { 60 } else { 30 };
        let min_interval = MinimumUpdateIntervalSettings::Custom(Duration::from_micros(1_000_000 / fps_val));
        let flags = ScreenCaptureFlags {
            output_path: temp_mp4_path.clone(),
            stop_flag: stop_flag.clone(),
            pause_flag: pause_flag.clone(),
            t0_qpc,
            audio_buf,
            sink: sink.clone(),
            bitrate_mbps,
            target_fps: fps_val as u32,
        };

        let control = if let Ok(win) = Window::from_contains_name("League of Legends (TM) Client") {
            let settings = Settings::new(
                win,
                CursorCaptureSettings::Default,
                DrawBorderSettings::WithoutBorder,
                SecondaryWindowSettings::Default,
                min_interval,
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                flags,
            );
            let ctrl = PovScreenCapture::start_free_threaded(settings)
                .map_err(|e| format!("Failed to start window capture: {}", e))?;
            CaptureBackend::Window(ctrl)
        } else {
            let monitor = Monitor::primary()
                .map_err(|e| format!("Failed to find primary monitor: {}", e))?;
            let settings = Settings::new(
                monitor,
                CursorCaptureSettings::Default,
                DrawBorderSettings::WithoutBorder,
                SecondaryWindowSettings::Default,
                min_interval,
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                flags,
            );
            let ctrl = PovScreenCapture::start_free_threaded(settings)
                .map_err(|e| format!("Failed to start monitor capture: {}", e))?;
            CaptureBackend::Monitor(ctrl)
        };

        Ok(Self {
            stop_flag,
            pause_flag,
            temp_mp4_path,
            sink,
            control: Some(control),
            loopback_thread,
            mux_thread,
            _mic_stream: mic_stream,
        })
    }

    pub fn set_paused(&self, paused: bool) {
        self.pause_flag.store(paused, Ordering::Relaxed);
    }

    /// Stops capture, finalizes IMFSinkWriter, and renames the MP4 to `final_path`.
    pub fn finish_and_save(mut self, final_path: &Path) -> Result<bool, String> {
        self.stop_flag.store(true, Ordering::Relaxed);
        self._mic_stream = None;
        if let Some(ctrl) = self.control.take() {
            let res = match ctrl {
                CaptureBackend::Window(c) => c.stop(),
                CaptureBackend::Monitor(c) => c.stop(),
            };
            if let Err(e) = res {
                warn!("Screen capture stop warning: {}", e);
            }
        }
        if let Some(h) = self.loopback_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.mux_thread.take() {
            let _ = h.join();
        }

        if let Ok(mut guard) = self.sink.lock() {
            if let Some(sw) = guard.take() {
                if let Err(e) = unsafe { sw.finalize_and_shutdown() } {
                    warn!("IMFSinkWriter finalize warning: {:?}", e);
                }
            }
        }

        if !self.temp_mp4_path.exists() {
            return Ok(false);
        }

        let size = std::fs::metadata(&self.temp_mp4_path)
            .map(|m| m.len())
            .unwrap_or(0);
        if size < 4096 {
            let _ = std::fs::remove_file(&self.temp_mp4_path);
            return Ok(false);
        }

        if let Some(parent) = final_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::rename(&self.temp_mp4_path, final_path)
            .map_err(|e| format!("Failed to save POV MP4 to {:?}: {}", final_path, e))?;
        Ok(true)
    }

    /// Aborts capture and deletes any temporary MP4 file.
    pub fn abort(mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        self._mic_stream = None;
        if let Some(h) = self.loopback_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.mux_thread.take() {
            let _ = h.join();
        }
        if let Some(ctrl) = self.control.take() {
            match ctrl {
                CaptureBackend::Window(c) => {
                    let _ = c.stop();
                }
                CaptureBackend::Monitor(c) => {
                    let _ = c.stop();
                }
            }
        }
        if let Ok(mut guard) = self.sink.lock() {
            if let Some(sw) = guard.take() {
                let _ = unsafe { sw.finalize_and_shutdown() };
            }
        }
        let _ = std::fs::remove_file(&self.temp_mp4_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn bench_pov_codec_comparison() {
        ensure_mf_started();
        let temp_dir = std::env::temp_dir().join("lvr_pov_bench");
        let _ = std::fs::create_dir_all(&temp_dir);

        let has_av1 = unsafe { has_hardware_encoder(&MFVideoFormat_AV1) };
        let has_hevc = unsafe { has_hardware_encoder(&MFVideoFormat_HEVC) };
        println!("Hardware encoders detected -> AV1: {}, HEVC: {}", has_av1, has_hevc);

        let run_case = |label: &str, bitrate_mbps: u32, fps: u32| -> u64 {
            let pause_flag = Arc::new(AtomicBool::new(false));
            let out_path = temp_dir.join(format!("{}.mp4", label.replace(' ', "_")));
            let _ = std::fs::remove_file(&out_path);
            eprintln!("[bench] starting {}", label);
            let handle = ScreenRecorderHandle::start(&temp_dir, pause_flag, bitrate_mbps, fps, None, None)
                .expect("start ScreenRecorderHandle");
            eprintln!("[bench] sleeping 6s for {}", label);
            std::thread::sleep(Duration::from_secs(6));
            eprintln!("[bench] finishing {}", label);
            let saved = handle.finish_and_save(&out_path).expect("finish_and_save");
            eprintln!("[bench] finished {} -> saved={}", label, saved);
            assert!(saved, "Expected {} to save valid MP4", label);
            let bytes = std::fs::metadata(&out_path).unwrap().len();
            let _ = std::fs::remove_file(&out_path);
            bytes
        };

        let old_high_bytes = run_case("old_8mbps_60fps", 8, 60);
        let mid_bytes = run_case("mid_6mbps_30fps", 6, 30);
        let new_rec_bytes = run_case("new_4mbps_30fps", 4, 30);

        let report = |name: &str, bytes: u64| {
            let mb = bytes as f64 / (1024.0 * 1024.0);
            let mb_per_min = mb * 10.0; // 6s * 10 = 60s
            let mb_per_30m = mb_per_min * 30.0;
            println!(
                "{:<22} | 6s: {:>6.2} MB | {:>6.2} MB/min | 30m game: {:>7.1} MB ({:.2} GB)",
                name,
                mb,
                mb_per_min,
                mb_per_30m,
                mb_per_30m / 1024.0
            );
        };

        println!("\n=== Real GPU POV Storage Benchmark (6s Live Capture Each) ===");
        report("8 Mbps 60 FPS", old_high_bytes);
        report("6 Mbps 30 FPS", mid_bytes);
        report("4 Mbps 30 FPS (Rec)", new_rec_bytes);

        let saved_vs_high = (1.0 - (new_rec_bytes as f64 / old_high_bytes as f64)) * 100.0;
        let saved_vs_mid = (1.0 - (new_rec_bytes as f64 / mid_bytes as f64)) * 100.0;
        println!(
            "Savings: {:.1}% smaller vs 8M/60fps | {:.1}% smaller vs 6M/30fps\n",
            saved_vs_high, saved_vs_mid
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}

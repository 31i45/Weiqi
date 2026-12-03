//! 落子音效：纯 Rust 合成短促的木质敲击声。
//!
//! 声音直接送进系统默认输出设备；没有可用设备或格式不支持时静默降级，
//! 不影响对局，并把原因留给设置页提示。合成与播放分离：样本由
//! [`stone_click`] 生成，播放器只负责排队与输出。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, Stream, StreamConfig};

/// 打开设备前的兜底采样率；成功打开后以设备采样率为准。
const FALLBACK_SAMPLE_RATE: u32 = 44_100;
/// 一次敲击的时长（秒）。
const CLICK_SECONDS: f32 = 0.09;
/// 输出队列上限：约 0.5 秒的样本，避免设备卡住时无限增长。
const MAX_QUEUED_SECONDS: f32 = 0.5;
/// 合成后的峰值振幅；留足余量，避免多声叠加时削波。
const PEAK: f32 = 0.45;

/// 合成一次落子敲击声。
///
/// 三个分量叠加：约 1 kHz 的快速衰减正弦模拟石子的清脆，约 190 Hz 的
/// 低频提供厚度，极短的噪声爆发模拟木质碰撞；开头 2 ms 淡入、结尾 8 ms
/// 淡出，避免爆音。输出为单声道 f32，峰值固定为 [`PEAK`]。
#[must_use]
pub fn stone_click(sample_rate: u32) -> Vec<f32> {
    let sample_rate = sample_rate.max(8_000);
    let count = (sample_rate as f32 * CLICK_SECONDS).round() as usize;
    let mut samples = Vec::with_capacity(count);
    let mut seed = 0x2545_F491_u32;
    for index in 0..count {
        let t = index as f32 / sample_rate as f32;
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = f32::from((seed >> 16) as u16) / 32_767.5 - 1.0;
        let body = (std::f32::consts::TAU * 1_040.0 * t).sin() * (-t / 0.012).exp();
        let thump = (std::f32::consts::TAU * 190.0 * t).sin() * (-t / 0.030).exp();
        let hiss = noise * (-t / 0.006).exp();
        let attack = (t / 0.002).min(1.0);
        samples.push((0.55 * body + 0.35 * thump + 0.25 * hiss) * attack);
    }

    let peak = samples.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
    if peak > 0.0 {
        let gain = PEAK / peak;
        for sample in &mut samples {
            *sample *= gain;
        }
    }

    let tail = (sample_rate as f32 * 0.008).round() as usize;
    let start = samples.len().saturating_sub(tail);
    let tail_len = samples.len() - start;
    for (index, sample) in samples[start..].iter_mut().enumerate() {
        *sample *= 1.0 - (index + 1) as f32 / tail_len as f32;
    }
    samples
}

/// 播放器：持有一个始终打开的音频流，落子时把合成样本塞进队列。
pub struct Sound {
    enabled: bool,
    queue: Arc<Mutex<VecDeque<f32>>>,
    channels: usize,
    sample_rate: u32,
    stream: Option<Stream>,
    error: Option<SoundError>,
}

/// 音频初始化失败的原因；保留底层错误文本，展示时按界面语言本地化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoundError {
    /// 系统没有默认输出设备。
    NoDevice,
    /// 无法读取默认输出配置。
    Config(String),
    /// 流创建成功但无法启动。
    Start(String),
    /// 无法创建输出流。
    Create(String),
    /// 采样格式不受支持。
    Unsupported(String),
}

impl SoundError {
    /// 按语言生成展示文案；`english` 为真时输出英文。
    #[must_use]
    pub fn message(&self, english: bool) -> String {
        match self {
            Self::NoDevice => {
                if english {
                    String::from("no available audio output device")
                } else {
                    String::from("没有可用的音频输出设备")
                }
            }
            Self::Config(detail) => {
                if english {
                    format!("cannot read audio output config: {detail}")
                } else {
                    format!("无法读取音频输出配置：{detail}")
                }
            }
            Self::Start(detail) => {
                if english {
                    format!("cannot start audio output: {detail}")
                } else {
                    format!("无法启动音频输出：{detail}")
                }
            }
            Self::Create(detail) => {
                if english {
                    format!("cannot create audio output: {detail}")
                } else {
                    format!("无法创建音频输出：{detail}")
                }
            }
            Self::Unsupported(detail) => {
                if english {
                    format!("unsupported audio sample format: {detail}")
                } else {
                    format!("不支持的音频采样格式：{detail}")
                }
            }
        }
    }
}

impl Sound {
    /// 打开默认输出设备；失败时保留原因并静默工作。
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        let mut sound = Self {
            enabled,
            queue: Arc::new(Mutex::new(VecDeque::new())),
            channels: 1,
            sample_rate: FALLBACK_SAMPLE_RATE,
            stream: None,
            error: None,
        };
        sound.open_output();
        sound
    }

    /// 是否可以发声（设备已打开且启用了音效）。
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// 是否成功打开了输出设备。
    #[must_use]
    pub fn available(&self) -> bool {
        self.stream.is_some()
    }

    /// 设备不可用的原因；正常时为 `None`。
    #[must_use]
    pub fn error(&self) -> Option<&SoundError> {
        self.error.as_ref()
    }

    /// 开启或关闭音效；关闭时不再合成新样本。
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            if let Ok(mut queue) = self.queue.lock() {
                queue.clear();
            }
        }
    }

    /// 播放一次落子声；未启用或没有设备时什么都不做。
    pub fn play_place(&self) {
        if !self.enabled || self.stream.is_none() {
            return;
        }
        let samples = stone_click(self.sample_rate);
        let cap = (self.sample_rate as f32 * MAX_QUEUED_SECONDS) as usize;
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        if queue.len() + samples.len() <= cap.max(samples.len()) {
            queue.extend(samples);
        }
    }

    fn open_output(&mut self) {
        let host = cpal::default_host();
        let Some(device) = host.default_output_device() else {
            self.error = Some(SoundError::NoDevice);
            return;
        };
        let supported = match device.default_output_config() {
            Ok(supported) => supported,
            Err(err) => {
                self.error = Some(SoundError::Config(err.to_string()));
                return;
            }
        };
        let format = supported.sample_format();
        let config: StreamConfig = supported.into();
        self.channels = usize::from(config.channels);
        self.sample_rate = config.sample_rate;
        match self.build_stream(&device, config, format) {
            Ok(stream) => match stream.play() {
                Ok(()) => self.stream = Some(stream),
                Err(err) => self.error = Some(SoundError::Start(err.to_string())),
            },
            Err(err) => self.error = Some(err),
        }
    }

    fn build_stream(
        &self,
        device: &cpal::Device,
        config: StreamConfig,
        format: SampleFormat,
    ) -> Result<Stream, SoundError> {
        let channels = usize::from(config.channels);
        let queue = Arc::clone(&self.queue);
        let err_fn = |err: cpal::Error| eprintln!("音频输出错误：{err}");
        macro_rules! build {
            ($sample:ty) => {
                device
                    .build_output_stream(
                        config,
                        move |data: &mut [$sample], _: &cpal::OutputCallbackInfo| {
                            fill(data, channels, &queue);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|err| SoundError::Create(err.to_string()))
            };
        }
        match format {
            SampleFormat::F32 => build!(f32),
            SampleFormat::F64 => build!(f64),
            SampleFormat::I16 => build!(i16),
            SampleFormat::I32 => build!(i32),
            SampleFormat::U16 => build!(u16),
            other => Err(SoundError::Unsupported(other.to_string())),
        }
    }
}

/// 用队列中的单声道样本填满输出缓冲；每个声道复制同一个值。
fn fill<T>(data: &mut [T], channels: usize, queue: &Mutex<VecDeque<f32>>)
where
    T: Sample + FromSample<f32>,
{
    if channels == 0 {
        return;
    }
    let Ok(mut queue) = queue.lock() else {
        for sample in data.iter_mut() {
            *sample = T::from_sample(0.0);
        }
        return;
    };
    for frame in data.chunks_mut(channels) {
        let value = queue.pop_front().unwrap_or(0.0);
        let sample = T::from_sample(value);
        for slot in frame.iter_mut() {
            *slot = sample;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stone_click_is_short_normalized_and_silent_at_the_tail() {
        let samples = stone_click(48_000);
        assert_eq!(
            samples.len(),
            (48_000.0 * CLICK_SECONDS).round() as usize,
            "时长应固定为 90 ms"
        );
        assert!(samples.iter().all(|sample| sample.is_finite()));
        let peak = samples.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(
            (peak - PEAK).abs() < 1e-3,
            "峰值应归一化到 {PEAK}，实际 {peak}"
        );
        assert_eq!(samples[0], 0.0, "开头淡入");
        assert_eq!(samples.last().copied(), Some(0.0), "结尾淡出");
    }

    #[test]
    fn stone_click_scales_with_sample_rate() {
        let low = stone_click(8_000);
        let high = stone_click(44_100);
        assert_eq!(low.len(), 720);
        assert!((high.len() as f32 / low.len() as f32 - 44_100.0 / 8_000.0).abs() < 0.01);
        assert!(
            low.iter().any(|sample| sample.abs() > 0.1),
            "低采样率仍应可听"
        );
    }

    #[test]
    fn sound_error_messages_are_bilingual() {
        let no_device = SoundError::NoDevice;
        assert!(no_device.message(false).contains("没有可用的音频输出设备"));
        assert!(
            no_device
                .message(true)
                .contains("no available audio output device")
        );
        let config = SoundError::Config(String::from("denied"));
        assert!(config.message(false).contains("denied"));
        assert!(
            config
                .message(true)
                .starts_with("cannot read audio output config")
        );
    }

    /// 真实音频设备冒烟：默认忽略，避免无声卡的 CI 失败。
    #[test]
    #[ignore = "需要真实音频设备；设置 WEIQI_TEST_AUDIO=1 后手动运行"]
    fn real_audio_device_opens_and_plays() {
        if std::env::var("WEIQI_TEST_AUDIO").as_deref() != Ok("1") {
            return;
        }
        let sound = Sound::new(true);
        assert!(
            sound.available(),
            "音频设备不可用：{}",
            sound
                .error()
                .map(|error| format!("{error:?}"))
                .unwrap_or_else(|| String::from("未知原因"))
        );
        sound.play_place();
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

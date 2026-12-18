//! Run acoustic echo cancellation away from both CoreAudio callbacks.
use aec3::{nodes::audio::AudioFormat, pipelines::linear};
use std::collections::VecDeque;

const FRAME: usize = 160;

#[derive(Default)]
struct Framer(VecDeque<f32>);

impl Framer {
    // Carry fractional callback boundaries across calls. AEC3 needs exactly
    // 10 ms regardless of the sample rate and buffer size of each device.
    fn push(&mut self, samples: Vec<f32>, rate: u32, mut send: impl FnMut(&[f32])) {
        let size = rate as usize / 100;
        if size == 0 {
            return;
        }
        self.0.extend(samples);
        while self.0.len() >= size {
            let mut frame = [0.; FRAME];
            for (i, sample) in frame.iter_mut().enumerate() {
                let start = i * size / FRAME;
                let end = ((i + 1) * size / FRAME).max(start + 1);
                *sample = self.0.range(start..end).sum::<f32>() / (end - start) as f32;
            }
            self.0.drain(..size);
            send(&frame);
        }
    }
}

pub(crate) enum Block {
    Render(Vec<f32>, u32),
    Capture(Vec<f32>, u32),
}

pub(crate) struct Echo {
    pipeline: linear::LinearPipeline,
    render: Framer,
    capture: Framer,
}

impl Echo {
    pub(crate) fn new() -> Result<Self, String> {
        let format = AudioFormat::ten_ms(16_000, 1);
        let pipeline = linear::builder(format, format)
            .enable_gain_controller2(false)
            .enable_noise_suppression(false)
            .enable_post_filter(false)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            pipeline,
            render: Framer::default(),
            capture: Framer::default(),
        })
    }

    pub(crate) fn process(
        &mut self,
        block: Block,
        mut emit: impl FnMut(&[f32]),
    ) -> Result<(), String> {
        let mut result = Ok(());
        let pipeline = &mut self.pipeline;
        match block {
            Block::Render(samples, rate) => self.render.push(samples, rate, |frame| {
                if let Err(e) = pipeline.handle_render_frame(frame) {
                    result = Err(e.to_string());
                }
            }),
            Block::Capture(samples, rate) => self.capture.push(samples, rate, |frame| {
                let mut clean = [0.; FRAME];
                match pipeline.process_capture_frame(frame, &mut clean) {
                    Ok(true) => emit(&clean),
                    Ok(false) => (),
                    Err(e) => result = Err(e.to_string()),
                }
            }),
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_boundaries_do_not_drift_across_device_rates() {
        for rate in [8000, 16000, 24000, 44100, 48000, 96000] {
            let mut framer = Framer::default();
            let mut emitted = 0;
            for chunk in vec![0.25; rate as usize].chunks(257) {
                framer.push(chunk.to_vec(), rate, |frame| {
                    assert_eq!(frame, &[0.25; FRAME]);
                    emitted += frame.len();
                });
            }
            assert_eq!(emitted, 16000);
            assert!(framer.0.is_empty());
        }
    }

    #[test]
    fn near_voice_survives_a_silent_render_reference() {
        let mut echo = Echo::new().unwrap();
        let mut energy = 0.;
        for n in 0..100 {
            echo.process(Block::Render(vec![0.; 441], 44100), |_| {})
                .unwrap();
            let mic = (0..480)
                .map(|i| 0.2 * ((n * 480 + i) as f32 * 0.04).sin())
                .collect();
            echo.process(Block::Capture(mic, 48000), |out| {
                energy += out.iter().map(|s| s * s).sum::<f32>();
            })
            .unwrap();
        }
        assert!(energy > 100., "near voice energy {energy}");
    }

    #[test]
    fn separates_delayed_speaker_echo_from_near_speech() {
        let mut echo = Echo::new().unwrap();
        let mut delay = VecDeque::from(vec![vec![0.; FRAME]; 6]);
        let mut seed = 42u32;
        let mut before = 0.;
        let mut after = 0.;
        let mut voice = 0.;
        let mut count = 0;
        for n in 0..600 {
            let render = (0..FRAME)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed as i32 as f32 / i32::MAX as f32) * 0.35
                })
                .collect::<Vec<_>>();
            delay.push_back(render.clone());
            let mut mic = delay.pop_front().unwrap();
            for (i, s) in mic.iter_mut().enumerate() {
                *s *= 0.45;
                if n >= 500 {
                    *s += 0.25 * ((n * FRAME + i) as f32 * 0.11).sin();
                }
            }
            if (300..500).contains(&n) {
                before += mic.iter().map(|x| x * x).sum::<f32>();
            }
            echo.process(Block::Render(render, 16000), |_| {}).unwrap();
            echo.process(Block::Capture(mic, 16000), |out| {
                count += 1;
                let energy = out.iter().map(|x| x * x).sum::<f32>();
                if (300..500).contains(&n) {
                    after += energy;
                }
                if n >= 500 {
                    voice += energy;
                }
            })
            .unwrap();
        }
        assert_eq!(count, 600);
        assert!(after < before * 0.1, "echo energy {after} / {before}");
        assert!(voice > before * 0.1, "near voice lost: {voice}");
    }
}

//! CommandZtain beta diagnostics. No stream URLs or credentials are displayed.
use super::App;

impl App {
    pub(super) fn reported_quality(&self) -> Option<String> {
        let (_, info) = self
            .audio_info
            .as_ref()
            .filter(|(g, _)| *g == self.generation)?;
        // Keep source metadata distinct from spatial output capabilities.
        let label = if info.atmos {
            "Atmos source (reported)".to_owned()
        } else {
            format!("{} (reported)", info.badge())
        };
        let mut parts = vec![label];
        if !info.codec.is_empty() {
            parts.push(info.codec.to_uppercase());
        }
        if !info.atmos {
            if let Some(kbps) = info.bitrate_kbps.filter(|v| *v > 0) {
                parts.push(format!("{kbps} kbps"));
            }
            if let Some(bits) = info.bit_depth.filter(|v| *v > 0) {
                parts.push(format!("{bits}-bit"));
            }
        }
        if let Some(hz) = info.sample_rate {
            let rate = if hz % 1000 == 0 {
                format!("{}", hz / 1000)
            } else {
                format!("{:.1}", hz as f64 / 1000.0)
            };
            parts.push(format!("{rate} kHz"));
        }
        if let Some(channels) = info.channels {
            parts.push(match channels {
                1 => "Mono".into(),
                2 => "Stereo".into(),
                n => format!("{n} channels"),
            });
        }
        Some(parts.join(" · "))
    }

    pub(super) fn commandztain_dialogs(&mut self, ctx: &egui::Context) {
        let mut open = self.nerd_stats_open;
        egui::Window::new("Stats for Nerds").open(&mut open).default_width(430.0).show(ctx, |ui| {
            ui.label("Source quality is reported metadata, not a bit-perfect output certification.");
            ui.label(format!("Manifest tasks (includes prefetch): {}", crate::manifest_audio::progress()));
            ui.separator();
            let requested = if self.prefer_atmos { "Prefer Atmos" } else if !self.hires_sources.is_empty() { "Try configured lossless addons" } else { "Standard playback" };
            ui.label(format!("Preference: {requested}"));
            ui.label(self.reported_quality().unwrap_or_else(|| "Playing quality: Unknown".into()));
            if let Some((_, info)) = self.audio_info.as_ref().filter(|(g, _)| *g == self.generation) {
                ui.label(format!("Source: {}", info.source));
                ui.label(format!("Decoder sample rate: {}", info.sample_rate.map(|v| format!("{v} Hz")).unwrap_or_else(|| "Unknown".into())));
                ui.label(format!("Decoder channels: {}", info.channels.map(|v| v.to_string()).unwrap_or_else(|| "Unknown".into())));
                ui.label(format!("Reported bit depth: {}", info.bit_depth.map(|v| v.to_string()).unwrap_or_else(|| "Unknown".into())));
                ui.label(format!("Reported bitrate: {}", info.bitrate_kbps.map(|v| format!("{v} kbps")).unwrap_or_else(|| "Unknown".into())));
            }
            ui.separator();
            ui.label(format!("Position: {:.1} s", self.audio.status.position().as_secs_f64()));
            ui.label(format!("Output buffer latency: {} ms", self.audio.status.latency().as_millis()));
            ui.label(format!("Buffering: {}", self.buffering));
            ui.label(format!("Crossfade active: {}", self.audio.status.mixing()));
            ui.label(format!("Output selection: {}", self.output_device.as_ref().map(|(_, n)| n.as_str()).unwrap_or("System default")));
            ui.small("Output bit depth, bit-perfect status, and network throughput: not measured in this beta.");
        });
        self.nerd_stats_open = open;
    }
}

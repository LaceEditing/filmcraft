//! Premiere Pro clip components (effects) ↔ FilmCraft effect instances, shared by the reader and
//! the writer. A parameter is decoded into a [`Canon`]: its value and keyframes in Premiere's own
//! terms (source-media ticks, normalised points, linear gain). Import converts a `Canon` into a
//! FilmCraft [`Param`]; export converts the FilmCraft `Param` back into a `Canon` and rewrites the
//! Premiere parameter only when the two differ, so untouched parameters stay byte-identical.
//!
//! Observed encoding (no specification exists; see the crate README):
//! `StartKeyframe` = `time,value,…` with time `-91445760000000000` (static value);
//! `Keyframes` = `time,value,f2,f3,in speed,in influence,out speed,out influence;` repeated, time
//! in source-media ticks. `f2` = 0 linear, 5 Bézier; with Bézier `f3` = 0 Bézier, 2 auto Bézier,
//! 4 continuous Bézier. Points are `x:y` normalised to the frame (Position) or source (Anchor).
//! Clip volume `Level` is linear gain where 0.177828 is 0 dB.

use filmcraft_geom::Vec2;
use filmcraft_project::effect::{EffectDef, EffectKind, ParamKind, find_effect_by_name};
use filmcraft_project::{Interpolation, Keyframe, Param, ParamValue};
use roxmltree::Node;

use crate::prproj_graph::{Index, TICKS_PER_SECOND};
use crate::xml::{child_text, num, path_text};

/// Stored clip volume of a clip at 0 dB (observed on every untouched clip): linear gain with
/// +15 dB of headroom above 1.0.
pub(crate) const UNITY_LEVEL: f64 = 0.177_827_941_003_892_3;
/// `StartKeyframe` time meaning "before the start of time" (a static value).
pub(crate) const STATIC_TIME: i64 = -91_445_760_000_000_000;
/// Times from the document are clamped to ±48 hours so no conversion can overflow.
pub(crate) const MAX_TIME: i64 = 48 * 3600 * TICKS_PER_SECOND;
const MAX_KEYS: usize = 100_000;

/// One component of a clip's component chain.
#[derive(Clone)]
pub(crate) struct Component<'a, 'i> {
    pub node: Node<'a, 'i>,
    pub match_name: &'a str,
    pub display: Option<&'a str>,
    pub audio: bool,
    pub params: Vec<Node<'a, 'i>>,
}

/// Read a component object (`VideoFilterComponent`, `AudioFilterComponent`, …).
pub(crate) fn component<'a, 'i>(ix: &Index<'a, 'i>, node: Node<'a, 'i>) -> Option<Component<'a, 'i>> {
    let (body, display, audio) = match crate::xml::child(node, "AudioComponent") {
        Some(a) => (crate::xml::child(a, "Component"), path_text(a, &["Component", "DisplayName"]), true),
        None => (crate::xml::child(node, "Component"), path_text(node, &["Component", "DisplayName"]), node.tag_name().name().starts_with("Audio")),
    };
    let body = body?;
    let match_name = child_text(node, "MatchName").or_else(|| child_text(node, "FilterMatchName")).unwrap_or("");
    let params = ix.list(body, &["Params"], "Param");
    Some(Component { node, match_name, display: display.filter(|d| !d.trim().is_empty()), audio, params })
}

/// The chain's components, in order.
pub(crate) fn chain<'a, 'i>(ix: &Index<'a, 'i>, chain: Node<'a, 'i>) -> Vec<Component<'a, 'i>> {
    ix.list(chain, &["ComponentChain", "Components"], "Component").into_iter().filter_map(|c| component(ix, c)).collect()
}

/// What a component becomes in FilmCraft.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Target {
    /// The intrinsic Motion / Opacity / clip volume.
    Motion,
    Opacity,
    Volume,
    /// Premiere-internal state FilmCraft has its own defaults for (channel volume, panner, …).
    Ignore,
    /// A FilmCraft effect with the same name.
    Effect(&'static EffectDef),
    Unsupported,
}

impl Component<'_, '_> {
    pub fn label(&self) -> &str {
        self.display.unwrap_or(self.match_name)
    }

    pub fn target(&self) -> Target {
        // Premiere's simple audio effects are "Internal …" components like the clip's own volume
        if self.audio
            && let Some(d) = AUDIO_EFFECT_GUIDS
                .iter()
                .find(|(g, _)| g.starts_with("Internal ") && g.eq_ignore_ascii_case(self.match_name))
                .and_then(|(_, id)| filmcraft_project::find_effect(id))
                .filter(|d| d.kind == EffectKind::Audio && !d.intrinsic)
        {
            return Target::Effect(d);
        }
        match self.match_name {
            "AE.ADBE Motion" => return Target::Motion,
            // a title's Vector Motion
            "AE.ADBE Graphic Group" => {
                return filmcraft_project::find_effect(filmcraft_project::graphic::VECTOR_MOTION).map_or(Target::Unsupported, Target::Effect);
            }
            "AE.ADBE Opacity" => return Target::Opacity,
            m if m.starts_with("Internal Volume") => return Target::Volume,
            m if m.starts_with("Internal") => return Target::Ignore,
            "" if self.display.is_none() => return Target::Ignore,
            _ => {}
        }
        let want = if self.audio { EffectKind::Audio } else { EffectKind::Video };
        // Premiere's own audio effects are saved by a GUID, usually without a display name
        if self.audio
            && let Some(id) = AUDIO_EFFECT_GUIDS.iter().find(|(g, _)| g.eq_ignore_ascii_case(self.match_name)).map(|(_, id)| *id)
            && let Some(d) = filmcraft_project::find_effect(id).filter(|d| d.kind == want && !d.intrinsic)
        {
            return Target::Effect(d);
        }
        let name = self.label().trim();
        let base = name.strip_suffix("(Legacy)").map(str::trim).unwrap_or(name);
        match find_effect_by_name(base) {
            Some(d) if d.kind == want && !d.intrinsic => Target::Effect(d),
            _ => Target::Unsupported,
        }
    }
}

/// Premiere's audio effects by the GUID it saves as their `FilterMatchName` → FilmCraft's effect.
/// Identified from a layout kit (every audio effect applied once, at defaults) by their parameter
/// names, and where several share a parameter set (DeNoise / DeReverb, Single-band / Tube-modeled
/// Compressor) by the order Premiere lists them in; Single-band Compressor, Parametric Equalizer,
/// Studio Reverb and Automatic Click Remover also appear with their display names in projects.
pub(crate) const AUDIO_EFFECT_GUIDS: &[(&str, &str)] = &[
    ("433322b0-d25a-4cfa-a4f1-4a1ab2d7615b", "declicker"),
    ("25f78adc-442b-4221-8a59-d19d3bf14687", "dehummer"),
    ("8edcd326-33de-4a4d-985b-f1bf48ed1427", "parametric_eq"),
    ("c4ad21d8-9748-4d79-b4a3-d88ab7e4be34", "analog_delay"),
    ("c5ca9e29-df07-42a6-8800-ba80324e5cbc", "channel_mixer_a"),
    ("1ffc7dd8-df1b-475b-bff6-f5240aa6a097", "chorus_flanger"),
    ("99c2e75f-0bdb-48d8-8b51-2bac2e26b2cf", "convolution_reverb"),
    ("ffbe710f-cd69-4139-ad26-65603616d9d4", "deesser"),
    ("9b66ab13-4d1b-469a-88c6-b807fcf1df16", "distortion"),
    ("f76dad9c-77da-477a-9939-eefefc5c23bd", "dynamics"),
    ("4f327230-f04c-4c34-9ea5-a998b4459221", "fft_filter"),
    ("d30b6731-3e00-4a11-9650-e816f58a9d12", "flanger"),
    ("3792d46f-5036-4be6-ab5a-177622246a5d", "graphic_eq"),
    ("0e133ef5-2371-48db-9b72-b4c441460391", "graphic_eq_20"),
    ("c6ba8ed5-e0d5-4ed9-a209-08adec9b18a9", "graphic_eq_30"),
    ("c23a8acb-affc-4ff4-9ca6-2b560b340a56", "guitar_suite"),
    ("e0b23f05-f1a7-4ef7-9b50-7ec3e3002058", "hard_limiter"),
    ("43f746b7-b34e-402b-8fb4-479cf3466264", "loudness_radar"),
    ("094e8ed0-1fcc-4bec-ac4a-b358c4ce1f27", "mastering"),
    ("3981e750-c8ae-40a2-889f-41a01c7efa03", "multiband_compressor"),
    ("ee38cdc5-5914-4a75-b7dd-73a265e55c31", "notch"),
    ("1eee85a7-3087-439e-906d-dc6204330e25", "dynamics_rack"),
    ("d7ca44f4-7ac1-4243-a79e-59e283b71cca", "phaser"),
    ("164b4e8a-7105-406b-b23b-1ef2cc4d8957", "pitch_shifter"),
    ("4d0a6193-2769-4497-a28e-30e42d1bc376", "scientific_filter"),
    ("2da3e2bc-5005-481c-bbeb-7689d3169edf", "single_band_compressor"),
    ("f527fd12-24bf-411f-a46e-5b997cec32d4", "tube_compressor"),
    ("fe767733-0969-46cf-bf45-fbf3d58ec46a", "stereo_expander"),
    ("7ea99d31-ca8f-454f-acd7-81a258efb336", "studio_reverb"),
    ("6e496ba0-3dbc-4c41-a272-7071daff0d95", "surround_reverb"),
    ("82882adc-18cb-475b-b237-597576a5e707", "vocal_enhancer"),
    ("c6762838-e451-4d22-9c90-b0eaa734605a", "denoise"),
    ("aeb0b5ea-5024-4f02-8097-81f8fd7aba92", "dereverb"),
    // Amplify (Left / Right gain), not Channel Volume: told apart by Premiere's own UI (Round 2)
    ("f14fee7d-fe5f-4202-b790-f53209e56411", "amplify"),
    // Premiere 26.5's Loudness Radar is saved under this plug-in style name
    ("3:24e81ecf 935d4253 26f4e4c3 3a945a38", "loudness_radar"),
    // the simple audio effects, saved by an internal name
    ("Internal Channel Volume", "channel_volume_a"),
    ("Internal Bass", "bass"),
    ("Internal Treble", "treble"),
    ("Internal Delay", "delay"),
    ("Internal Highpass", "highpass"),
    ("Internal Lowpass", "lowpass"),
    ("Internal Bandpass", "bandpass"),
    ("Internal Bandreject", "simple_notch"),
    ("Internal Parameteric EQ", "simple_eq"),
    ("Internal MultitapDelay", "multitap_delay"),
    ("Internal Invert", "invert_a"),
    ("Internal Audio Balance", "balance_a"),
    ("Internal Audio Fill Left", "fill_left"),
    ("Internal Audio Fill Right", "fill_right"),
    ("Internal Audio Swap Channels", "swap_channels"),
];

/// How Premiere's audio effect settings (all saved as 0…1) read in FilmCraft's units: (FilmCraft
/// effect, Premiere parameter name, FilmCraft parameter, conversion). Each scale was measured in
/// Premiere 26.5 by setting the saved number to 0, 0.5 and 1 and reading what Premiere shows
/// (Round 2 audio scales). Settings not listed keep Premiere's value when saving back.
pub(crate) const AUDIO_PARAMS: &[(&str, &str, &str, Conv)] = &[
    ("single_band_compressor", "Threshold", "threshold", Conv::Lin(-60.0, 0.0)),
    ("single_band_compressor", "Ratio", "ratio", Conv::Lin(1.0, 30.0)),
    ("single_band_compressor", "Attack", "attack", Conv::Lin(0.0, 500.0)),
    ("single_band_compressor", "Release", "release", Conv::Lin(0.0, 5000.0)),
    ("single_band_compressor", "Gain", "output", Conv::Lin(-30.0, 30.0)),
    ("tube_compressor", "Threshold", "threshold", Conv::Lin(-60.0, 0.0)),
    ("tube_compressor", "Ratio", "ratio", Conv::Lin(1.0, 30.0)),
    ("tube_compressor", "Gain", "output", Conv::Lin(-30.0, 30.0)),
    ("hard_limiter", "Maximum Amplitude", "max", Conv::Lin(-100.0, 0.0)),
    ("hard_limiter", "Input Boost", "boost", Conv::Lin(-100.0, 50.0)),
    ("hard_limiter", "Look-Ahead Time", "lookahead", Conv::Lin(5.0, 20.0)),
    ("hard_limiter", "Release Time", "release", Conv::Lin(40.0, 200.0)),
    ("hard_limiter", "Link Channels", "link", Conv::Flag(1)),
    ("declicker", "Threshold", "threshold", Conv::Lin(1.0, 100.0)),
    ("declicker", "Complexity", "complexity", Conv::Lin(1.0, 100.0)),
    ("denoise", "Amount", "amount", Conv::Lin(0.0, 100.0)),
    // Amount n as n·100 %: FilmCraft's DeReverb then comes within 0.3–0.7 dB of Premiere's level
    // and 1–2 dB per third octave on the Round 5 B2 speech, closer than off at every Amount (its
    // display is normalised in Premiere; Auto Gain, Make-Up and the shelf are not read)
    ("dereverb", "Amount", "amount", Conv::Lin(0.0, 100.0)),
    // Make-Up n 0.5 with Auto Gain off brings Premiere's level up by 10.0 dB (Round 5 B2.5)
    ("dereverb", "Auto Gain", "auto_gain", Conv::Flag(1)),
    ("dereverb", "Make-Up Gain", "makeup", Conv::Lin(0.0, 20.0)),
    // the scales of [`deesser_settings`], which reads them; these write them back
    ("deesser", "Mode", "mode", Conv::Choice(2)),
    ("deesser", "Center Frequency", "frequency", Conv::Lin(500.0, 12000.0)),
    ("deesser", "Bandwidth", "bandwidth", Conv::Lin(100.0, 7500.0)),
    ("deesser", "Threshold", "threshold", Conv::Lin(-80.0, 0.0)),
    ("dynamics_rack", "AutoGate Enabled", "gate_on", Conv::Flag(1)),
    ("dynamics_rack", "AutoGate Threshold", "gate_threshold", Conv::Lin(-60.0, 0.0)),
    // (Premiere 2027's scales, from the milliseconds its state keeps beside them: 0.0909 is an
    // attack of 1.0, 0.1111 of 1.2; 0.0816 a release of 86.74, 0.1111 of 100; 0.27814 a hold
    // of 27.887, 0.009 of 1.0)
    ("dynamics_rack", "AutoGate Attack", "gate_attack", Conv::Lin(0.1, 10.0)),
    ("dynamics_rack", "AutoGate Release", "gate_release", Conv::Lin(50.0, 500.0)),
    ("dynamics_rack", "AutoGate Hold", "gate_hold", Conv::Lin(0.1, 100.0)),
    ("dynamics_rack", "Compressor Enabled", "comp_on", Conv::Flag(1)),
    ("dynamics_rack", "Compressor Threshold", "comp_threshold", Conv::Lin(-60.0, 0.0)),
    ("dynamics_rack", "Compressor Ratio", "comp_ratio", Conv::Lin(1.0, 8.0)),
    ("dynamics_rack", "Limiter Enabled", "lim_on", Conv::Flag(1)),
    ("dynamics_rack", "Limiter Threshold", "lim_threshold", Conv::Lin(-60.0, 0.0)),
    ("multiband_compressor", "Threshold 1", "b1_threshold", Conv::Lin(-60.0, 0.0)),
    ("multiband_compressor", "Threshold 2", "b2_threshold", Conv::Lin(-60.0, 0.0)),
    ("multiband_compressor", "Threshold 3", "b3_threshold", Conv::Lin(-60.0, 0.0)),
    ("multiband_compressor", "Threshold 4", "b4_threshold", Conv::Lin(-60.0, 0.0)),
    ("multiband_compressor", "Ratio 1", "b1_ratio", Conv::Lin(1.0, 30.0)),
    ("multiband_compressor", "Ratio 2", "b2_ratio", Conv::Lin(1.0, 30.0)),
    ("multiband_compressor", "Ratio 3", "b3_ratio", Conv::Lin(1.0, 30.0)),
    ("multiband_compressor", "Ratio 4", "b4_ratio", Conv::Lin(1.0, 30.0)),
    ("multiband_compressor", "Gain 1", "b1_gain", Conv::Lin(-18.0, 18.0)),
    ("multiband_compressor", "Gain 2", "b2_gain", Conv::Lin(-18.0, 18.0)),
    ("multiband_compressor", "Gain 3", "b3_gain", Conv::Lin(-18.0, 18.0)),
    ("multiband_compressor", "Gain 4", "b4_gain", Conv::Lin(-18.0, 18.0)),
    ("studio_reverb", "Room Size", "room", Conv::Lin(1.0, 100.0)),
    ("studio_reverb", "Dry Output Level", "dry", Conv::Lin(0.0, 100.0)),
    ("studio_reverb", "Wet Output Level", "wet", Conv::Lin(0.0, 100.0)),
    ("amplify", "Left", "gain", Conv::Lin(-96.0, 48.0)),
    ("amplify", "Right", "gain", Conv::Lin(-96.0, 48.0)),
    // linear gain on the clip volume's scale (15 dB at 1, 0 dB at 0.1778…)
    ("channel_volume_a", "Left", "left", Conv::FxDb),
    ("channel_volume_a", "Right", "right", Conv::FxDb),
    ("bass", "Boost", "boost", Conv::Lin(-24.0, 24.0)),
    ("treble", "Boost", "boost", Conv::Lin(-24.0, 24.0)),
    ("delay", "Delay", "delay", Conv::Lin(0.0, 2.0)),
    ("delay", "Feedback", "feedback", Conv::Lin(0.0, 100.0)),
    ("delay", "Mix", "mix", Conv::Lin(0.0, 100.0)),
    // 10 Hz at 0, 5 950 Hz at 0.5, 23 770 Hz at 1: the square of the saved number
    ("highpass", "Cutoff", "cutoff", Conv::Sq(10.0, 23770.0)),
    ("lowpass", "Cutoff", "cutoff", Conv::Sq(10.0, 23770.0)),
    ("bandpass", "Cutoff", "center", Conv::Sq(10.0, 23770.0)),
    // Q 0.1 at 0, 2.575 at 0.5 (the default), 10 at 1: a second-order band-pass of that Q
    // fits Premiere Pro 27.0's renders at 0.1, 0.25, 0.5, 0.75 and 1 within 0.02 dB
    ("bandpass", "Q", "q", Conv::Sq(0.1, 10.0)),
    ("pitch_shifter", "Transpose Ratio", "semitones", Conv::Ratio),
    ("loudness_radar", "Target Loudness", "target", Conv::Lin(-36.0, -6.0)),
    ("parametric_eq", "Gain", "master_gain", Conv::Lin(-96.0, 48.0)),
    ("parametric_eq", "Low Shelf Enable", "low_on", Conv::Flag(1)),
    ("parametric_eq", "Low Shelf Frequency", "low_freq", Conv::Lin(20.0, 24000.0)),
    ("parametric_eq", "Low Shelf Gain", "low_gain", Conv::Lin(-48.0, 48.0)),
    ("parametric_eq", "High Shelf Enable", "high_on", Conv::Flag(1)),
    ("parametric_eq", "High Shelf Frequency", "high_freq", Conv::Lin(20.0, 24000.0)),
    ("parametric_eq", "High Shelf Gain", "high_gain", Conv::Lin(-48.0, 48.0)),
    ("parametric_eq", "EQ Band 1 Enable", "b1_on", Conv::Flag(1)),
    ("parametric_eq", "EQ Band 1 Center Frequency", "b1_freq", Conv::Lin(20.0, 24000.0)),
    ("parametric_eq", "EQ Band 1 Gain", "b1_gain", Conv::Lin(-48.0, 48.0)),
    ("parametric_eq", "EQ Band 1 Q", "b1_q", Conv::Lin(0.0, 10000.0)),
    ("parametric_eq", "EQ Band 2 Enable", "b2_on", Conv::Flag(1)),
    ("parametric_eq", "EQ Band 2 Center Frequency", "b2_freq", Conv::Lin(20.0, 24000.0)),
    ("parametric_eq", "EQ Band 2 Gain", "b2_gain", Conv::Lin(-48.0, 48.0)),
    ("parametric_eq", "EQ Band 2 Q", "b2_q", Conv::Lin(0.0, 10000.0)),
    ("parametric_eq", "EQ Band 3 Enable", "mid_on", Conv::Flag(1)),
    ("parametric_eq", "EQ Band 3 Center Frequency", "mid_freq", Conv::Lin(20.0, 24000.0)),
    ("parametric_eq", "EQ Band 3 Gain", "mid_gain", Conv::Lin(-48.0, 48.0)),
    ("parametric_eq", "EQ Band 3 Q", "mid_q", Conv::Lin(0.0, 10000.0)),
    ("parametric_eq", "EQ Band 4 Enable", "b4_on", Conv::Flag(1)),
    ("parametric_eq", "EQ Band 4 Center Frequency", "b4_freq", Conv::Lin(20.0, 24000.0)),
    ("parametric_eq", "EQ Band 4 Gain", "b4_gain", Conv::Lin(-48.0, 48.0)),
    ("parametric_eq", "EQ Band 4 Q", "b4_q", Conv::Lin(0.0, 10000.0)),
    ("parametric_eq", "EQ Band 5 Enable", "b5_on", Conv::Flag(1)),
    ("parametric_eq", "EQ Band 5 Center Frequency", "b5_freq", Conv::Lin(20.0, 24000.0)),
    ("parametric_eq", "EQ Band 5 Gain", "b5_gain", Conv::Lin(-48.0, 48.0)),
    ("parametric_eq", "EQ Band 5 Q", "b5_q", Conv::Lin(0.0, 10000.0)),
    ("parametric_eq", "Low Shelf Filter Order", "low_steep", Conv::Flag(1)),
    ("parametric_eq", "High Shelf Filter Order", "high_steep", Conv::Flag(1)),
    ("parametric_eq", "High-Pass Filter Enable", "hp_on", Conv::Flag(1)),
    ("parametric_eq", "High-Pass Cutoff Frequency", "hp_freq", Conv::Lin(20.0, 24000.0)),
    ("parametric_eq", "High-Pass Slope", "hp_slope", Conv::Slope),
    ("parametric_eq", "Low-Pass Filter Enable", "lp_on", Conv::Flag(1)),
    ("parametric_eq", "Low-Pass Cutoff Frequency", "lp_freq", Conv::Lin(20.0, 24000.0)),
    ("parametric_eq", "Low-Pass Slope", "lp_slope", Conv::Slope),
];

/// The Parametric Equalizer's pass-filter slopes in dB/Oct, in the order of FilmCraft's choice
/// (Premiere saves a slope as dB/Oct ÷ 60: 0.4 is its default 24 dB/Oct).
const SLOPE_DB: [f64; 7] = [6.0, 12.0, 18.0, 24.0, 30.0, 36.0, 48.0];

/// Index of the [`SLOPE_DB`] entry nearest a saved slope.
fn nearest_slope(saved: f64) -> usize {
    let db = saved * 60.0;
    SLOPE_DB.iter().enumerate().min_by(|a, b| (a.1 - db).abs().total_cmp(&(b.1 - db).abs())).map_or(3, |(i, _)| i)
}

/// Class of an audio effect's numeric settings; one at 1.0 is saved without a value.
const AUDIO_PARAM_CLASS: &str = "a714635e";

/// Premiere's Dynamics Processing as FilmCraft's compressor ([`dynamics_curve`]).
pub(crate) struct Dynamics {
    pub threshold: f64,
    pub ratio: f64,
    /// The RMS detector (Premiere's `Peak/RMS` 0; 1, the default, is Peak).
    pub rms: bool,
    /// Output Gain in dB: 96·n − 48 (Round 5 B2.4: n 0.6 is +9.6 dB).
    pub output: f64,
    /// Input Gain in dB: 192·n − 96 (Round 5 B2.4: n 0.6 lifts −40 dB to −20.8 through the
    /// identity curve).
    pub input: f64,
    /// 0 dB: the curve's corners are sharp, unless Spline Curves rounds them (FilmCraft's 6 dB).
    pub knee: f64,
    pub attack: f64,
    pub release: f64,
}

/// Premiere's Dynamics Processing as FilmCraft's threshold / ratio compressor, when its transfer
/// curve is one. The curve is `Number of X/Y Pairs` (n·7) points `Location…` → `Value…`, both in
/// dB = 100·n − 100 (Round 5 B2.4: the default (0,0) (0.8,0.8) (1,1) is the identity line). It maps
/// when it follows the identity line up to a knee and one straight segment above it, unanimated.
/// `None` for any other curve (an expander, several knees). Premiere mutes what Input Gain lifts
/// above 0 dBFS (B2.4: −10 dB through +19.2 dB comes out at −92 dB); FilmCraft does not.
pub(crate) fn dynamics_curve(c: &Component) -> Option<Dynamics> {
    let value = |name: &str| fixed(c, name);
    let output = (96.0 * value("Output Gain")? - 48.0).clamp(-40.0, 40.0);
    let input = (192.0 * value("Input Gain")? - 96.0).clamp(-40.0, 40.0);
    let rms = value("Peak/RMS").is_some_and(|v| v < 0.5);
    let knee = if value("Spline Curves").is_some_and(|v| v >= 0.5) { 6.0 } else { 0.0 };
    let (attack, release) = dynamics_timing(c, rms);
    let dynamics = |threshold: f64, ratio: f64| Dynamics { threshold, ratio, rms, output, input, knee, attack, release };
    let n = (value("Number of X/Y Pairs")? * 7.0).round() as usize;
    if !(2..=7).contains(&n) {
        return None;
    }
    let db = |v: f64| 100.0 * v - 100.0;
    let mut pts = Vec::with_capacity(n);
    for i in 1..=n {
        pts.push((db(value(&format!("Location{i}"))?), db(value(&format!("Value{i}"))?)));
    }
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let knee = pts.iter().take_while(|p| (p.0 - p.1).abs() < 0.05).count();
    let (threshold, _) = *pts.get(knee.checked_sub(1)?)?;
    if knee == pts.len() {
        // the identity line: nothing is compressed
        return Some(dynamics(threshold.clamp(-60.0, 0.0), 1.0));
    }
    let slope = |p: &(f64, f64)| (p.0 - threshold > 1e-6).then(|| (p.1 - threshold) / (p.0 - threshold));
    let s = slope(pts.last()?)?;
    let straight = pts[knee..].iter().all(|p| slope(p).is_some_and(|k| (k - s).abs() < 1e-3));
    (straight && (0.0..1.0).contains(&s) && (-60.0..=0.0).contains(&threshold)).then(|| dynamics(threshold, (1.0 / s.max(1.0 / 30.0)).min(30.0)))
}

/// FilmCraft attack and release (ms) that give Premiere's 63 % times on Round 5 B2.4's steps
/// (−40 → −10 → −40 dB through 4:1 above −20 dB). Premiere takes 8.5 ms to attack and 19.5 ms to
/// release at its defaults (Level Detector attack n 0.002, release 0.05; Gain Processor attack
/// 0.048, release 0.05; Lookahead 0.006); 11.5 / 158.5 ms with the detector at 0.02 / 0.5;
/// 43.5 / 79.5 ms with the gain processor at 0.2 / 0.5; an 11.5 ms attack with no lookahead;
/// and 3 ms longer to attack, 2 ms shorter to release with the RMS detector. The times here are
/// linear in each setting through those points. FilmCraft's peak detector takes 1.5·a + 1 ms to
/// attack and r ms to release; its RMS detector a + 7 and r + 14.5 ms.
fn dynamics_timing(c: &Component, rms: bool) -> (f64, f64) {
    let value = |name: &str, default: f64| fixed(c, name).unwrap_or(default);
    let attack = 8.5 + 166.7 * (value("Level Detector - Attack Time", 0.002) - 0.002) + 230.0 * (value("Gain Processor - Attack Time", 0.048) - 0.048)
        - 500.0 * (value("Lookahead Time", 0.006) - 0.006);
    let release = 19.5 + 308.9 * (value("Level Detector - Release Time", 0.05) - 0.05) + 133.3 * (value("Gain Processor - Release Time", 0.05) - 0.05);
    let (a, r) = if rms { (attack + 3.0 - 7.0, release - 2.0 - 14.5) } else { ((attack - 1.0) / 1.5, release) };
    (a.clamp(0.1, 500.0), r.clamp(1.0, 5000.0))
}

/// Premiere's DeEsser as FilmCraft's ([`deesser_settings`]).
pub(crate) struct DeEsser {
    pub multiband: bool,
    pub frequency: f64,
    pub bandwidth: f64,
    pub threshold: f64,
    pub reduction: f64,
}

/// Premiere's DeEsser settings in FilmCraft's DeEsser. Premiere keeps them normalised and, in the
/// filter's `OpaqueData`, in its own units (Round 5 B2: Threshold −80·(1 − n) dBFS, Center
/// Frequency 500 + 11 500·n Hz, Bandwidth 100 + 7 400·n Hz); its Max Reduction is not a setting,
/// and 10 dB matches its renders best. FilmCraft then comes within 0.3–1.3 dB of Premiere per
/// third octave on the kit's eight settings (3.1 dB on average with the effect off). `None` with
/// Output Sibilance Only on, or animated.
pub(crate) fn deesser_settings(c: &Component) -> Option<DeEsser> {
    if fixed(c, "Output Sibilance Only").is_some_and(|v| v >= 0.5) {
        return None;
    }
    Some(DeEsser {
        multiband: fixed(c, "Mode").is_none_or(|v| v >= 0.5),
        frequency: (500.0 + 11_500.0 * fixed(c, "Center Frequency")?).clamp(500.0, 12_000.0),
        bandwidth: (100.0 + 7_400.0 * fixed(c, "Bandwidth")?).clamp(100.0, 8_000.0),
        threshold: (-80.0 * (1.0 - fixed(c, "Threshold")?)).clamp(-80.0, 0.0),
        reduction: 10.0,
    })
}

/// A component setting's normalised value, when it is not animated.
fn fixed(c: &Component, name: &str) -> Option<f64> {
    let p = c.params.iter().copied().find(|p| child_text(*p, "Name").is_some_and(|n| n.trim().eq_ignore_ascii_case(name)))?;
    match decode(p, Conv::Lin(0.0, 1.0))? {
        Canon { value: Val::F(v), keys } if keys.is_empty() => Some(v),
        _ => None,
    }
}

/// Whether FilmCraft reads this audio effect's settings (else it comes in switched off).
pub(crate) fn audio_effect_read(id: &str) -> bool {
    AUDIO_PARAMS.iter().any(|(e, ..)| *e == id) || matches!(id, "invert_a" | "fill_left" | "fill_right" | "swap_channels")
}

/// The targets of a chain's components. Only the first Motion, Opacity and clip volume of a clip
/// map onto FilmCraft's intrinsic effects; a second one (Premiere allows it) is left as it is.
pub(crate) fn targets(comps: &[Component]) -> Vec<Target> {
    let (mut motion, mut opacity, mut volume) = (false, false, false);
    comps
        .iter()
        .map(|c| {
            let t = c.target();
            let seen = match t {
                Target::Motion => std::mem::replace(&mut motion, true),
                Target::Opacity => std::mem::replace(&mut opacity, true),
                Target::Volume => std::mem::replace(&mut volume, true),
                _ => false,
            };
            if seen { Target::Ignore } else { t }
        })
        .collect()
}

/// How a Premiere value converts to a FilmCraft one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Conv {
    Float,
    /// Linear gain ↔ dB (clip volume).
    Db,
    Bool,
    /// `x:y` normalised to the sequence frame ↔ pixels.
    FramePoint,
    /// `x:y` normalised to the source frame ↔ pixels.
    SourcePoint,
    /// A popup's 0-based index (observed: Blur Dimensions 0 = Horizontal and Vertical, Ultra Key
    /// Setting 3 = Custom); the list length bounds it.
    Choice(usize),
    /// A colour as one integer: four 16-bit channels A, R, G, B, high byte first (observed:
    /// `0xff00_4800_e000_0000` is Ultra Key's default green, `0xff00_0000_0000_0000` black).
    Color,
    /// A number FilmCraft holds multiplied by this factor (Premiere's Gaussian Blur "Amount" ↔
    /// FilmCraft's Blurriness).
    Scale(f64),
    /// A popup whose value `on` is FilmCraft's switch on, any other value off (the current
    /// Gaussian Blur's Edge Behavior: 1, its default, repeats the edge pixels; written 1 / 0).
    Flag(i64),
    /// A 0…1 number standing for `lo + (hi − lo)·n` (Premiere's audio effect settings).
    Lin(f64, f64),
    /// A 0…1 number standing for `lo + (hi − lo)·n²` (audio filter cutoffs).
    Sq(f64, f64),
    /// Pitch Shifter's Transpose Ratio (0…1 for a ratio of 0.5…2) ↔ semitones.
    Ratio,
    /// An audio effect's gain on the clip volume's scale ([`Conv::Db`]: 0 dB at 0.1778…, +15 dB
    /// at 1).
    FxDb,
    /// A pass-filter slope saved as dB/Oct ÷ 60 ↔ the index of the nearest [`SLOPE_DB`].
    Slope,
    /// Opacity's blend mode as Premiere saves it (its first "Blend Mode": [`BLEND_CODES`]) ↔
    /// FilmCraft's (the menu's order).
    BlendCode,
    /// Its second "Blend Mode": the menu position counting the separators.
    BlendMenu,
}

/// Premiere's saved code of each blend mode, in the menu's (and FilmCraft's) order: Normal 18,
/// Dissolve 6, Darken 3, Multiply 17… (measured in Premiere 26.5).
const BLEND_CODES: [i64; 27] = [18, 6, 3, 17, 1, 13, 4, 11, 22, 2, 14, 12, 19, 23, 8, 24, 15, 20, 9, 5, 7, 25, 26, 10, 21, 0, 16];

/// The menu position of each mode, counting the separators after Dissolve, Darker Color, Lighter
/// Color, Hard Mix and Divide.
fn blend_menu_position(index: usize) -> i64 {
    let separators = [1usize, 6, 11, 18, 22].iter().filter(|s| index > **s).count();
    (index + separators) as i64
}

/// Match name of Premiere's current Gaussian Blur (the one that is not "Legacy").
pub(crate) const IMPACT_BLUR: &str = "AE.Impact_Blur_FX";
/// Blurriness per unit of that blur's Amount. Measured on a Premiere render of Amount 2, 5, 20
/// and 50 (a Gaussian in linear light, as the legacy blur): σ ≈ 1.624 px per unit of Amount
/// (least squares through 0; 3.37, 8.24, 32.9 and 81.0 px). FilmCraft's Blurriness is
/// σ / 0.285, so Blurriness = Amount × 1.624 / 0.285.
pub(crate) const IMPACT_BLUR_AMOUNT: f64 = 1.624 / 0.285;

/// One Premiere parameter mapped onto a FilmCraft parameter.
pub(crate) struct Mapping<'a, 'i> {
    pub node: Node<'a, 'i>,
    pub effect: &'static str,
    pub param: &'static str,
    pub conv: Conv,
}

/// The mapped parameters of a component and the names of those that could not be mapped.
/// Whether a parameter only marks a group in Effect Controls and so holds no setting: its heading
/// (control type 11: Ultra Key's Matte Generation, Turbulent Displace's Evolution Options, a
/// title's Transform), which stores whether the group is expanded, or its end (type 12, always
/// `false` in the projects seen; unnamed, or named after the group or its last parameter, as
/// Turbulent Displace's second "Random Seed").
pub(crate) fn is_group_marker(p: Node<'_, '_>) -> bool {
    child_text(p, "ParameterControlType").is_some_and(|t| matches!(t.trim(), "11" | "12"))
}

pub(crate) fn mappings<'a, 'i>(c: &Component<'a, 'i>, target: Target) -> (Vec<Mapping<'a, 'i>>, Vec<String>) {
    let mut out = Vec::new();
    let mut unmapped = Vec::new();
    let named = |n: &str| c.params.iter().copied().find(|p| child_text(*p, "Name").is_some_and(|x| x.trim().eq_ignore_ascii_case(n)));
    let mut add = |node: Option<Node<'a, 'i>>, effect: &'static str, param: &'static str, conv: Conv| {
        if let Some(node) = node {
            out.push(Mapping { node, effect, param, conv });
        }
    };
    match target {
        Target::Motion => {
            add(named("Position"), "motion", "position", Conv::FramePoint);
            add(named("Scale"), "motion", "scale", Conv::Float);
            add(named("Scale Width"), "motion", "scale_width", Conv::Float);
            add(named("Rotation"), "motion", "rotation", Conv::Float);
            add(named("Anchor Point"), "motion", "anchor", Conv::SourcePoint);
            add(named("Anti-flicker Filter"), "motion", "anti_flicker", Conv::Float);
            for (name, id) in [("Crop Left", "crop_left"), ("Crop Top", "crop_top"), ("Crop Right", "crop_right"), ("Crop Bottom", "crop_bottom")] {
                add(named(name), "motion", id, Conv::Float);
            }
            // Uniform Scale is Motion's one boolean parameter; it is saved without a name.
            let uniform = c
                .params
                .iter()
                .copied()
                .find(|p| child_text(*p, "Name").is_none_or(|n| n.trim().is_empty()) && start_value(*p).is_some_and(|v| v == "true" || v == "false"));
            add(uniform, "motion", "uniform_scale", Conv::Bool);
        }
        Target::Effect(def) if def.id == filmcraft_project::graphic::VECTOR_MOTION => {
            // as Motion's, in the title's own pixels (0.5:0.5 is its centre)
            let id = def.id;
            add(named("Position"), id, "position", Conv::SourcePoint);
            add(named("Scale"), id, "scale", Conv::Float);
            add(named("Scale Width"), id, "scale_width", Conv::Float);
            add(named("Rotation"), id, "rotation", Conv::Float);
            add(named("Anchor Point"), id, "anchor", Conv::SourcePoint);
            let uniform = c
                .params
                .iter()
                .copied()
                .find(|p| child_text(*p, "Name").is_none_or(|n| n.trim().is_empty()) && start_value(*p).is_some_and(|v| v == "true" || v == "false"));
            add(uniform, id, "uniform_scale", Conv::Bool);
        }
        Target::Opacity => {
            add(named("Opacity"), "opacity", "opacity", Conv::Float);
            // two parameters named Blend Mode: the mode's code (read), then its menu position
            // (kept up to date when the mode is written; older projects leave it stale)
            let mut blend = c.params.iter().copied().filter(|p| child_text(*p, "Name").is_some_and(|n| n.trim().eq_ignore_ascii_case("Blend Mode")));
            add(blend.next(), "opacity", "blend", Conv::BlendCode);
            add(blend.next(), "opacity", "blend", Conv::BlendMenu);
        }
        Target::Volume => add(named("Level"), "volume", "level", Conv::Db),
        Target::Effect(def) if def.id == "gaussian_blur" && c.match_name == IMPACT_BLUR => {
            // Premiere's current Gaussian Blur: Amount (and Thickness, the same with Uniform Blur
            // on, as in every project seen) is the strength; the rest has no FilmCraft equivalent
            add(named("Amount"), "gaussian_blur", "blurriness", Conv::Scale(IMPACT_BLUR_AMOUNT));
            // Edge Behavior 1 (the default) keeps the edges opaque, as Repeat Edge Pixels
            add(named("Edge Behavior"), "gaussian_blur", "repeat_edge", Conv::Flag(1));
            for (name, neutral) in [("Uniform Blur", "true"), ("Chromatic Aberration", "0")] {
                if named(name).and_then(start_value).is_some_and(|v| v.trim_end_matches('.') != neutral) {
                    unmapped.push(name.to_string());
                }
            }
        }
        // Premiere saves every setting of its audio effects normalized to 0…1 (Maximum Amplitude
        // −0.1 dB is 0.999, an Attack of a few ms 0.02), on scales not measured yet: none is read
        // or written as if it were in the effect's units
        Target::Effect(def) if def.kind == EffectKind::Audio => {
            for p in c.params.iter().filter(|p| !is_group_marker(**p)) {
                let Some(name) = child_text(*p, "Name").map(str::trim).filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("Bypass")) else { continue };
                match AUDIO_PARAMS.iter().find(|(e, n, ..)| *e == def.id && n.eq_ignore_ascii_case(name)) {
                    Some((_, _, param, conv)) if decode(*p, *conv).is_some() => out.push(Mapping { node: *p, effect: def.id, param, conv: *conv }),
                    _ => {
                        if !unmapped.iter().any(|u| u == name) {
                            unmapped.push(name.to_string());
                        }
                    }
                }
            }
        }
        Target::Effect(def) => {
            // the legacy Gaussian Blur's Repeat Edge Pixels (parameter 3) is saved without a name
            // by current Premiere versions (on by default: 6 601 of 6 601 in the projects seen)
            if def.id == "gaussian_blur" {
                let repeat = c.params.iter().copied().find(|p| {
                    child_text(*p, "Name").is_none_or(|n| n.trim().is_empty())
                        && child_text(*p, "ParameterID").map(str::trim) == Some("3")
                        && start_value(*p).is_some_and(|v| v == "true" || v == "false")
                });
                if let Some(n) = repeat {
                    out.push(Mapping { node: n, effect: def.id, param: "repeat_edge", conv: Conv::Bool });
                }
            }
            // a name Premiere uses for several parameters of one effect (Lumetri's "Intensity")
            // cannot be mapped by name; each FilmCraft parameter takes at most one value
            let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
            for p in c.params.iter().filter(|p| !is_group_marker(**p)) {
                if let Some(n) = child_text(*p, "Name").map(str::trim).filter(|n| !n.is_empty()) {
                    *counts.entry(n.to_ascii_lowercase()).or_insert(0) += 1;
                }
            }
            let mut taken = std::collections::HashSet::new();
            for p in c.params.iter().filter(|p| !is_group_marker(**p)) {
                let Some(name) = child_text(*p, "Name").map(str::trim).filter(|n| !n.is_empty()) else { continue };
                if counts.get(&name.to_ascii_lowercase()).copied().unwrap_or(0) > 1 {
                    if !unmapped.iter().any(|u| u == name) {
                        unmapped.push(name.to_string());
                    }
                    continue;
                }
                let Some(pd) = def.params.iter().find(|d| d.label.eq_ignore_ascii_case(name)).filter(|d| taken.insert(d.id)) else {
                    unmapped.push(name.to_string());
                    continue;
                };
                let conv = match pd.kind {
                    ParamKind::Float { .. } | ParamKind::Angle => Conv::Float,
                    ParamKind::Bool => Conv::Bool,
                    ParamKind::Point => Conv::SourcePoint,
                    // blend-mode popups use an enumeration of Premiere's own (0 and 18 are both
                    // common defaults in saved projects); every other popup is a 0-based index
                    ParamKind::Choice(list) if !name.eq_ignore_ascii_case("Blend Mode") => Conv::Choice(list.len()),
                    ParamKind::Color => Conv::Color,
                    _ => {
                        unmapped.push(name.to_string());
                        continue;
                    }
                };
                // only a value of the right shape maps (a slider saved as text is left alone)
                if decode(*p, conv).is_some() {
                    out.push(Mapping { node: *p, effect: def.id, param: pd.id, conv });
                } else {
                    unmapped.push(name.to_string());
                }
            }
        }
        Target::Ignore | Target::Unsupported => {}
    }
    (out, unmapped)
}

// ---------------------------------------------------------------------------------------------
// Values in Premiere's terms
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Val {
    F(f64),
    /// Normalised point.
    P(f64, f64),
    B(bool),
    /// Packed A, R, G, B, 16 bits each.
    C(u64),
}

#[derive(Clone, Debug)]
pub(crate) struct Key {
    /// Source-media ticks.
    pub t: i64,
    pub v: Val,
    /// (`f2`, `f3`).
    pub kind: (u8, u8),
    /// (in, out) influence.
    pub infl: (f64, f64),
    /// (in, out) speed relative to the straight line of the segment on that side (1 = its own
    /// speed, 0 = flat): Premiere stores speeds in the value's units per second (`f4`, `f6`).
    pub slope: (Option<f64>, Option<f64>),
    /// The key's original text, reused when the key is written back unchanged.
    pub raw: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Canon {
    pub value: Val,
    pub keys: Vec<Key>,
}

/// Clip speed and frame sizes needed to convert points (and compare key times).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ctx {
    pub speed: f64,
    pub frame: (f64, f64),
    pub src: (f64, f64),
}

/// A key's time in FilmCraft from Premiere's and back: both keep a clip's keyframes in its media
/// time (where its In point is), so it is the same number, kept in range.
pub(crate) fn key_time(t: i64) -> i64 {
    t.clamp(-MAX_TIME, MAX_TIME)
}

impl Ctx {
    /// How far apart two source times may be and still be the same key after a round trip.
    fn tolerance(&self) -> i64 {
        (self.speed.ceil() as i64).max(1) + 1
    }
}

fn parse_val(s: &str, conv: Conv) -> Option<Val> {
    let s = s.trim();
    match conv {
        Conv::Float | Conv::Db | Conv::FxDb | Conv::Scale(_) | Conv::Lin(..) | Conv::Sq(..) | Conv::Ratio => {
            s.parse::<f64>().ok().filter(|v| v.is_finite()).map(Val::F)
        }
        // on its step (0.40000000596 is 24 dB/Oct), so an unchanged slope compares equal
        Conv::Slope => s.parse::<f64>().ok().filter(|v| v.is_finite()).map(|n| Val::F(SLOPE_DB[nearest_slope(n)] / 60.0)),
        Conv::Bool => match s {
            "true" | "1" => Some(Val::B(true)),
            "false" | "0" => Some(Val::B(false)),
            _ => None,
        },
        Conv::FramePoint | Conv::SourcePoint => {
            let (x, y) = s.split_once(':')?;
            let (x, y) = (x.trim().parse::<f64>().ok()?, y.trim().parse::<f64>().ok()?);
            (x.is_finite() && y.is_finite()).then_some(Val::P(x, y))
        }
        Conv::Choice(len) => {
            let n = s.trim_end_matches('.').parse::<i64>().ok()?;
            (n >= 0 && (n as usize) < len).then_some(Val::F(n as f64))
        }
        Conv::BlendCode | Conv::BlendMenu => s.trim_end_matches('.').parse::<i64>().ok().filter(|n| (0..64).contains(n)).map(|n| Val::F(n as f64)),
        Conv::Color => s.parse::<u64>().ok().map(Val::C),
        Conv::Flag(on) => s.trim_end_matches('.').parse::<i64>().ok().map(|n| Val::F(if n == on { on as f64 } else { 0.0 })),
    }
}

/// Packed Premiere colour → RGBA 0..1. A channel whose low byte is clear is an 8-bit value in the
/// high byte (`0xff00` = 1.0); anything else is read as 16-bit.
fn unpack_color(c: u64) -> [f32; 4] {
    let ch = |shift: u32| {
        let field = ((c >> shift) & 0xFFFF) as u32;
        if field & 0xFF == 0 { (field >> 8) as f32 / 255.0 } else { field as f32 / 65535.0 }
    };
    [ch(32), ch(16), ch(0), ch(48)]
}

fn pack_color(rgba: [f32; 4]) -> u64 {
    let ch = |v: f32| ((v.clamp(0.0, 1.0) * 255.0).round() as u64) << 8;
    (ch(rgba[3]) << 48) | (ch(rgba[0]) << 32) | (ch(rgba[1]) << 16) | ch(rgba[2])
}

/// The value field of a parameter's `StartKeyframe`.
pub(crate) fn start_value<'a>(p: Node<'a, '_>) -> Option<&'a str> {
    child_text(p, "StartKeyframe").and_then(|s| s.split(',').nth(1)).map(str::trim).or_else(|| child_text(p, "CurrentValue").map(str::trim))
}

/// A Premiere parameter in Premiere's terms.
pub(crate) fn decode(p: Node<'_, '_>, conv: Conv) -> Option<Canon> {
    let mut keys = Vec::new();
    // A video parameter's keyframes play only while its stopwatch is on (`IsTimeVarying` true):
    // with the stopwatch off Premiere keeps the keys in the file but plays the static value.
    // Audio parameters never write the flag, and their keyframes always play.
    let audio = p.tag_name().name().starts_with("Audio");
    let animated = audio || child_text(p, "IsTimeVarying").is_some_and(|v| v.trim() == "true");
    if animated && let Some(text) = child_text(p, "Keyframes") {
        for raw in text.split(';').take(MAX_KEYS) {
            let f: Vec<&str> = raw.split(',').collect();
            let (Some(t), Some(v)) = (f.first().and_then(|t| t.trim().parse::<i64>().ok()), f.get(1).and_then(|v| parse_val(v, conv))) else { continue };
            if t == STATIC_TIME {
                continue;
            }
            let num_at = |i: usize| f.get(i).and_then(|x| x.trim().parse::<f64>().ok()).filter(|x| x.is_finite());
            let code = |i: usize| f.get(i).and_then(|x| x.trim().parse::<u8>().ok()).unwrap_or(0);
            keys.push(Key {
                t: t.clamp(-MAX_TIME, MAX_TIME),
                v,
                kind: (code(2), code(3)),
                infl: (num_at(5).unwrap_or(0.0), num_at(7).unwrap_or(0.0)),
                // the stored speeds for now; made relative to their segments below
                slope: (num_at(4), num_at(6)),
                raw: Some(raw.trim().to_string()),
            });
        }
    }
    keys.sort_by_key(|k| k.t);
    keys.dedup_by_key(|k| k.t);
    let unit = speed_unit(p);
    let slopes: Vec<_> = (0..keys.len())
        .map(|i| {
            let (key, before, after) = (keys.get(i), i.checked_sub(1).and_then(|j| keys.get(j)), keys.get(i + 1));
            let side = |speed: Option<f64>, a: Option<&Key>, b: Option<&Key>| speed.zip(a.zip(b)).and_then(|(s, (a, b))| segment_slope(s, unit, a, b));
            key.map_or((None, None), |k| (side(k.slope.0, before, Some(k)), side(k.slope.1, Some(k), after)))
        })
        .collect();
    for (k, s) in keys.iter_mut().zip(slopes) {
        k.slope = s;
    }
    // an audio effect setting at 1 (the top of its 0…1 range) is saved with no value at all
    let audio_top = || {
        (matches!(conv, Conv::Lin(..) | Conv::Sq(..) | Conv::Ratio | Conv::FxDb | Conv::Flag(_) | Conv::Slope | Conv::Choice(2..))
            && p.attribute("ClassID").is_some_and(|c| c.starts_with(AUDIO_PARAM_CLASS)))
        .then_some(Val::F(1.0))
    };
    let value = start_value(p).and_then(|v| parse_val(v, conv)).or_else(|| keys.first().map(|k| k.v.clone())).or_else(audio_top)?;
    Some(Canon { value, keys })
}

/// The units Premiere stores a parameter's keyframe speeds in, per second: the value's own, except
/// Motion's Scale, whose speeds are tenths (a straight 100 → 300 % ramp over 2 s stores 10).
fn speed_unit(p: Node<'_, '_>) -> f64 {
    match child_text(p, "Name").map(str::trim) {
        Some("Scale" | "Scale Width") => 10.0,
        _ => 1.0,
    }
}

/// How far apart two keyframe values are: a number's difference, a point's distance.
fn distance(a: &Val, b: &Val) -> Option<f64> {
    match (a, b) {
        (Val::F(x), Val::F(y)) => Some((y - x).abs()),
        (Val::P(x1, y1), Val::P(x2, y2)) => Some((x2 - x1).hypot(y2 - y1)),
        _ => None,
    }
}

/// A stored `speed` (in `unit`s per second) on the segment from `a` to `b`, relative to the
/// segment's straight-line speed. Speeds point along the segment (their sign is not used).
fn segment_slope(speed: f64, unit: f64, a: &Key, b: &Key) -> Option<f64> {
    let dt = b.t.saturating_sub(a.t) as f64 / crate::prproj_graph::TICKS_PER_SECOND as f64;
    let dv = distance(&a.v, &b.v)?;
    (dt > 0.0 && dv > 1e-12).then(|| speed.abs() * unit * dt / dv).filter(|m| m.is_finite())
}

/// The inverse of [`segment_slope`]: the speed Premiere stores for `slope` on that segment.
fn segment_speed(slope: f64, unit: f64, a: &Key, b: &Key) -> f64 {
    let dt = b.t.saturating_sub(a.t) as f64 / crate::prproj_graph::TICKS_PER_SECOND as f64;
    let speed = distance(&a.v, &b.v).map_or(0.0, |dv| slope * dv / dt / unit);
    if dt > 0.0 && speed.is_finite() { speed } else { 0.0 }
}

/// A keyframe's interpolation from its codes (Round 5 B6, set in Effect Controls: Auto Bézier is
/// (5, 4), its speeds half the segment's slope at the ends; Continuous Bézier is (5, 2), each key
/// leaving at the speed it arrives at).
fn interp_of(kind: (u8, u8)) -> Interpolation {
    match kind {
        (4, _) => Interpolation::Hold,
        (5, 4) => Interpolation::AutoBezier,
        (5, 2) => Interpolation::ContinuousBezier,
        (5, _) => Interpolation::Bezier,
        _ => Interpolation::Linear,
    }
}

fn kind_of(i: Interpolation) -> (u8, u8) {
    match i {
        Interpolation::Linear => (0, 0),
        Interpolation::Hold => (4, 0),
        Interpolation::Bezier | Interpolation::EaseIn | Interpolation::EaseOut => (5, 0),
        Interpolation::AutoBezier => (5, 4),
        Interpolation::ContinuousBezier => (5, 2),
    }
}

fn to_value(v: &Val, conv: Conv, ctx: &Ctx) -> ParamValue {
    match (v, conv) {
        (Val::F(x), Conv::Db | Conv::FxDb) => ParamValue::Float(if *x > 0.0 { (20.0 * (x / UNITY_LEVEL).log10()).max(-200.0) } else { -200.0 }),
        (Val::F(x), Conv::Choice(_)) => ParamValue::Choice(x.round().max(0.0) as u32),
        (Val::F(x), Conv::Flag(on)) => ParamValue::Bool(x.round() as i64 == on),
        // an effect colour has no alpha in Premiere (some projects save it as 0): opaque
        (Val::C(c), _) => {
            let [r, g, b, _] = unpack_color(*c);
            ParamValue::Color([r, g, b, 1.0])
        }
        (Val::F(x), Conv::Scale(k)) => ParamValue::Float(x * k),
        (Val::F(n), Conv::Lin(lo, hi)) => ParamValue::Float(lo + (hi - lo) * n.clamp(0.0, 1.0)),
        (Val::F(n), Conv::Sq(lo, hi)) => ParamValue::Float(lo + (hi - lo) * n.clamp(0.0, 1.0).powi(2)),
        (Val::F(n), Conv::Ratio) => ParamValue::Float(12.0 * (0.5 + 1.5 * n.clamp(0.0, 1.0)).log2()),
        (Val::F(n), Conv::Slope) => ParamValue::Choice(nearest_slope(*n) as u32),
        // (an unknown code is Normal)
        (Val::F(code), Conv::BlendCode) => ParamValue::Choice(BLEND_CODES.iter().position(|c| *c == *code as i64).unwrap_or(0) as u32),
        (Val::F(pos), Conv::BlendMenu) => ParamValue::Choice((0..BLEND_CODES.len()).find(|i| blend_menu_position(*i) == *pos as i64).unwrap_or(0) as u32),
        (Val::F(x), _) => ParamValue::Float(*x),
        (Val::B(b), _) => ParamValue::Bool(*b),
        (Val::P(x, y), Conv::FramePoint) => ParamValue::Vec2(Vec2::new(x * ctx.frame.0, y * ctx.frame.1)),
        (Val::P(x, y), _) => ParamValue::Vec2(Vec2::new(x * ctx.src.0, y * ctx.src.1)),
    }
}

fn from_value(v: &ParamValue, conv: Conv, ctx: &Ctx) -> Option<Val> {
    let norm = |p: f64, size: f64| if p.is_nan() || size <= 0.0 { 0.5 } else { p / size };
    Some(match (v, conv) {
        (ParamValue::Float(db), Conv::Db) => Val::F(UNITY_LEVEL * 10f64.powf(db / 20.0)),
        (ParamValue::Float(db), Conv::FxDb) => Val::F((UNITY_LEVEL * 10f64.powf(db.min(15.0) / 20.0)).clamp(0.0, 1.0)),
        (ParamValue::Float(x), Conv::Float) => Val::F(*x),
        (ParamValue::Float(x), Conv::Scale(k)) if k != 0.0 && k.is_finite() => Val::F(x / k),
        (ParamValue::Float(x), Conv::Lin(lo, hi)) if hi != lo => Val::F(((x - lo) / (hi - lo)).clamp(0.0, 1.0)),
        (ParamValue::Float(x), Conv::Sq(lo, hi)) if hi != lo => Val::F(((x - lo) / (hi - lo)).clamp(0.0, 1.0).sqrt()),
        (ParamValue::Float(semis), Conv::Ratio) => Val::F(((2f64.powf(semis.clamp(-12.0, 12.0) / 12.0) - 0.5) / 1.5).clamp(0.0, 1.0)),
        (ParamValue::Choice(n), Conv::Choice(len)) if (*n as usize) < len => Val::F(*n as f64),
        (ParamValue::Choice(n), Conv::Slope) => Val::F(SLOPE_DB.get(*n as usize)? / 60.0),
        (ParamValue::Choice(n), Conv::BlendCode) => Val::F(*BLEND_CODES.get(*n as usize)? as f64),
        (ParamValue::Choice(n), Conv::BlendMenu) if (*n as usize) < BLEND_CODES.len() => Val::F(blend_menu_position(*n as usize) as f64),
        (ParamValue::Color(c), Conv::Color) => Val::C(pack_color(*c)),
        (ParamValue::Bool(b), Conv::Bool) => Val::B(*b),
        (ParamValue::Bool(b), Conv::Flag(on)) => Val::F(if *b { on as f64 } else { 0.0 }),
        (ParamValue::Vec2(p), Conv::FramePoint) => Val::P(norm(p.x, ctx.frame.0), norm(p.y, ctx.frame.1)),
        (ParamValue::Vec2(p), Conv::SourcePoint) => Val::P(norm(p.x, ctx.src.0), norm(p.y, ctx.src.1)),
        _ => return None,
    })
}

/// Premiere → FilmCraft.
pub(crate) fn to_param(c: &Canon, conv: Conv, ctx: &Ctx) -> Param {
    let mut p = Param::new(to_value(&c.value, conv, ctx));
    for k in &c.keys {
        let mut kf = Keyframe::new(filmcraft_time::Tick(key_time(k.t)), to_value(&k.v, conv, ctx));
        kf.interp = interp_of(k.kind);
        if kf.interp != Interpolation::Linear {
            if k.infl.0 > 0.0 {
                kf.in_influence = k.infl.0.min(1.0);
            }
            if k.infl.1 > 0.0 {
                kf.out_influence = k.infl.1.min(1.0);
            }
        }
        // a Bézier or Continuous Bézier key's handles carry its speeds, which Premiere plays;
        // Auto Bézier's are worked out from the neighbours ([`Param::key_slopes`])
        if matches!(kf.interp, Interpolation::Bezier | Interpolation::ContinuousBezier) {
            (kf.in_slope, kf.out_slope) = k.slope;
        }
        p.keyframes.push(kf);
    }
    p.keyframes.sort_by_key(|k| k.time);
    p.keyframes.dedup_by_key(|k| k.time);
    if let Some(k) = p.keyframes.first() {
        p.value = k.value.clone();
    }
    p
}

/// A track fader's Volume as FilmCraft keeps it: Premiere saves a linear gain (1 is 0 dB), FilmCraft
/// a level in dB within `range`, keyframes at their sequence times. A handle's speed is in the
/// units it was saved in, so the keys come in without theirs (a straight or held segment has
/// none; an eased one keeps its shape, not its exact speed).
pub(crate) fn fader_param(c: &Canon, range: (f64, f64)) -> Param {
    let db = |v: &ParamValue| match v {
        ParamValue::Float(g) if *g > 0.0 => ParamValue::Float((20.0 * g.log10()).clamp(range.0, range.1)),
        _ => ParamValue::Float(range.0),
    };
    let mut p = to_param(c, Conv::Float, &Ctx { speed: 1.0, frame: (0.0, 0.0), src: (0.0, 0.0) });
    p.value = db(&p.value);
    for k in &mut p.keyframes {
        k.value = db(&k.value);
        (k.in_slope, k.out_slope) = (None, None);
    }
    p
}

/// The text of a track fader's Volume for FilmCraft's level `p` (dB, keyframes at sequence
/// times): the inverse of [`fader_param`]. Silence (`floor` dB or lower) is a gain of 0.
pub(crate) fn fader_text(p: &Param, floor: f64) -> Option<ParamText> {
    let ctx = Ctx { speed: 1.0, frame: (0.0, 0.0), src: (0.0, 0.0) };
    Some(encode_new(&fader_canon(p, floor)?, &ctx))
}

/// FilmCraft's fader level `p` (dB) in Premiere's terms: linear gains, keyframes at sequence times.
pub(crate) fn fader_canon(p: &Param, floor: f64) -> Option<Canon> {
    let gain = |v: &ParamValue| match v {
        ParamValue::Float(db) if db.is_finite() && *db > floor => ParamValue::Float(10f64.powf(db.min(15.0) / 20.0)),
        _ => ParamValue::Float(0.0),
    };
    let mut linear = p.clone();
    linear.value = gain(&linear.value);
    for k in &mut linear.keyframes {
        k.value = gain(&k.value);
        (k.in_slope, k.out_slope) = (None, None);
    }
    from_param(&linear, Conv::Float, &Ctx { speed: 1.0, frame: (0.0, 0.0), src: (0.0, 0.0) })
}

/// The number a parameter's new text gives it (its `StartKeyframe` value), for an audio effect's
/// state ([`param_list`]).
pub(crate) fn state_value(t: &ParamText) -> Option<f64> {
    t.start_keyframe.split(',').nth(1)?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// An audio effect's own state with new values.
///
/// Premiere's audio effects keep their settings twice: as the component's parameters, and in its
/// `OpaqueData`, the effect's own state, which is what Premiere plays when it opens a project. As
/// Premiere Pro 2027 saves an effect once a setting was changed, that state is a property list
/// whose `ParamList` holds every parameter after the first (Bypass) as a 32-bit float, in order
/// (one saved with no value, the top of its range, is 1); an effect left at its defaults has no
/// list (no state at all, or a reference to a factory preset). `values` are the parameters' values after Bypass, in order;
/// `changed` says which of them are new. An existing list keeps its text but for the changed
/// values; without one, a list is made of all of them. `None`: the state is in another shape
/// (a list of another length, something that is not a property list) and is left alone.
pub(crate) fn param_list(state: Option<&str>, values: &[f64], changed: &[bool]) -> Option<String> {
    let float = |v: f64| format!("<float>{}</float>", v as f32);
    let has_list = state.is_some_and(|s| s.contains("<key>ParamList</key>"));
    let Some(state) = state.filter(|_| has_list) else {
        // nothing there, or a factory preset by name: the whole list
        if state.is_some_and(|s| !s.trim().is_empty() && !s.contains("<key>FactoryPreset</key>")) {
            return None;
        }
        let floats: String = values.iter().map(|v| format!("{}\n", float(*v))).collect();
        return Some(format!(
            "<?xml version='1.0'?>\n<prop.map version='4'>\n<prop.list>\n<prop.pair>\n<key>ParamList</key>\n<array>\n<array.type><float/></array.type>\n{floats}</array>\n</prop.pair>\n<prop.pair>\n<key>Type</key>\n<int type='signed' size='32'>0</int>\n</prop.pair>\n<prop.pair>\n<key>Version</key>\n<float>1</float>\n</prop.pair>\n</prop.list>\n</prop.map>\n"
        ));
    };
    let start = state.find("<key>ParamList</key>")?;
    let end = start + state.get(start..)?.find("</array>")?;
    let body = state.get(start..end)?;
    // the list's floats, by position in the text
    let mut spans = Vec::new();
    let mut at = 0;
    while let Some(i) = body.get(at..).and_then(|b| b.find("<float>")) {
        let open = at + i;
        let close = open + body.get(open..)?.find("</float>")? + "</float>".len();
        spans.push((open, close));
        at = close;
    }
    if spans.len() != values.len() {
        return None;
    }
    let mut out = String::with_capacity(state.len() + 16);
    out.push_str(state.get(..start)?);
    let mut last = 0;
    for (i, (open, close)) in spans.iter().enumerate() {
        out.push_str(body.get(last..*open)?);
        match (values.get(i), changed.get(i)) {
            (Some(v), Some(true)) => out.push_str(&float(*v)),
            _ => out.push_str(body.get(*open..*close)?),
        }
        last = *close;
    }
    out.push_str(body.get(last..)?);
    out.push_str(state.get(end..)?);
    Some(out)
}

/// One parameter after Bypass, for an audio effect's binary state ([`binary_state`]).
pub(crate) struct StateParam {
    /// The number the project has for it (0…1; none saved is 1).
    pub old: f64,
    /// The number written now, when it changed.
    pub new: Option<f64>,
    /// How the number reads in the effect's own units, when FilmCraft knows.
    pub conv: Option<Conv>,
    /// An on/off switch ("… Enabled"): one byte in the Dynamics effect's state.
    pub switch: bool,
}

/// Whether an effect's state is binary (a text state is a property list: [`param_list`]).
pub(crate) fn is_binary_state(state: &[u8]) -> bool {
    state.contains(&0) || std::str::from_utf8(state).is_err()
}

/// A 0…1 setting in the effect's own units, for the conversions an audio effect's state uses.
pub(crate) fn state_units(conv: Conv, n: f64) -> Option<f64> {
    match conv {
        Conv::Lin(lo, hi) => Some(lo + (hi - lo) * n),
        Conv::Sq(lo, hi) => Some(lo + (hi - lo) * n * n),
        Conv::Flag(_) | Conv::Bool | Conv::Choice(_) => Some(n),
        _ => None,
    }
}

/// An audio effect's binary state with new values.
///
/// Some of Premiere's audio effects keep their state ([`param_list`]) as numbers, not text. Two
/// layouts, as Premiere Pro 2027 saves them:
/// - a byte, `" nafetS"`, a 32-bit count, then one little-endian 32-bit float per parameter after
///   Bypass, in order (DeEsser, DeReverb, Single-band and Multiband Compressor; DeReverb's has
///   one more float at the end);
/// - the number of parameters as 32 bits, then every parameter after Bypass in order, a switch
///   as one byte and any other as a float (Dynamics).
///
/// The floats are in the effect's own units (a DeEsser Threshold of −30 dB is −30, its 0.625 as a
/// parameter) or, in DeReverb's state, the parameters' own 0…1. Which, is read from the state:
/// from the parameters whose two forms differ. A changed value is written only where the state
/// agrees with the parameter it replaces. `None`: another layout, a state that does not agree
/// with its parameters, or a changed parameter on a scale FilmCraft does not know; the state is
/// then left alone.
pub(crate) fn binary_state(state: &[u8], params: &[StateParam]) -> Option<Vec<u8>> {
    // where each parameter's value is, and how many bytes it has
    let mut places = Vec::with_capacity(params.len());
    if state.get(1..8) == Some(b" nafetS".as_slice()) {
        for i in 0..params.len() {
            places.push((12usize.checked_add(i.checked_mul(4)?)?, 4usize));
        }
        if state.len() < 12usize.checked_add(params.len().checked_mul(4)?)? {
            return None;
        }
    } else {
        let count = u32::from_le_bytes(state.get(..4)?.try_into().ok()?);
        if count as usize != params.len().checked_add(1)? {
            return None;
        }
        let mut at = 4usize;
        for p in params {
            let size = if p.switch { 1 } else { 4 };
            places.push((at, size));
            at = at.checked_add(size)?;
        }
        if at != state.len() {
            return None;
        }
    }
    let read = |(at, size): (usize, usize)| -> Option<f64> {
        let b = state.get(at..at.checked_add(size)?)?;
        Some(match size {
            1 => f64::from(*b.first()?),
            _ => f64::from(f32::from_le_bytes(b.try_into().ok()?)),
        })
    };
    let near = |a: f64, b: f64| (a - b).abs() <= 2e-3 * a.abs().max(b.abs()).max(1.0);
    // the units the state is in: the parameters whose two forms differ say
    let (mut own, mut unit) = (0usize, 0usize);
    for (p, place) in params.iter().zip(&places) {
        let Some(real) = p.conv.and_then(|c| state_units(c, p.old)) else { continue };
        if near(real, p.old) {
            continue;
        }
        let have = read(*place)?;
        own += usize::from(near(have, real));
        unit += usize::from(near(have, p.old));
    }
    let in_own_units = match (own, unit) {
        (1.., 0) => Some(true),
        (0, 1..) => Some(false),
        // nothing tells them apart: only a value that is the same either way can be written
        (0, 0) => None,
        _ => return None,
    };
    let mut out = state.to_vec();
    for (p, place) in params.iter().zip(&places) {
        let Some(new) = p.new else { continue };
        let conv = p.conv?;
        let form = |n: f64| -> Option<f64> {
            let real = state_units(conv, n)?;
            match in_own_units {
                Some(true) => Some(real),
                Some(false) => Some(n),
                None => near(real, n).then_some(n),
            }
        };
        // the state has to agree with the parameter it replaces
        if !near(read(*place)?, form(p.old)?) {
            return None;
        }
        let v = form(new)?;
        let (at, size) = *place;
        let slot = out.get_mut(at..at.checked_add(size)?)?;
        match size {
            1 => slot.copy_from_slice(&[u8::from(v >= 0.5)]),
            _ => slot.copy_from_slice(&(v as f32).to_le_bytes()),
        }
    }
    Some(out)
}

/// FilmCraft → Premiere. `None` when the value has another shape than the conversion expects.
pub(crate) fn from_param(p: &Param, conv: Conv, ctx: &Ctx) -> Option<Canon> {
    let value = from_value(&p.value, conv, ctx)?;
    let mut keys = Vec::with_capacity(p.keyframes.len());
    for (j, k) in p.keyframes.iter().enumerate() {
        keys.push(Key {
            t: key_time(k.time.0),
            v: from_value(&k.value, conv, ctx)?,
            kind: kind_of(k.interp),
            infl: if k.interp == Interpolation::Linear { (0.0, 0.0) } else { (k.in_influence, k.out_influence) },
            slope: match k.interp {
                Interpolation::Bezier | Interpolation::AutoBezier | Interpolation::ContinuousBezier => p.key_slopes(j),
                // FilmCraft's presets as Premiere Bézier keys: flat on the eased side, the line's
                // own speed on the other
                Interpolation::EaseIn => (Some(0.0), Some(1.0)),
                Interpolation::EaseOut => (Some(1.0), Some(0.0)),
                _ => (None, None),
            },
            raw: None,
        });
    }
    Some(Canon { value, keys })
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

fn same_val(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::F(x), Val::F(y)) => close(*x, *y),
        (Val::P(x1, y1), Val::P(x2, y2)) => close(*x1, *x2) && close(*y1, *y2),
        (Val::B(x), Val::B(y)) => x == y,
        // the colour itself, to 8 bits (its saved alpha means nothing)
        (Val::C(x), Val::C(y)) => unpack_color(*x).iter().zip(unpack_color(*y)).take(3).all(|(a, b)| (a - b).abs() < 0.6 / 255.0),
        _ => false,
    }
}

fn same_key(a: &Key, b: &Key, tol: i64) -> bool {
    // Hold (4) and Bézier (5) are told apart; other codes all read as Linear
    let family = |k: &Key| if matches!(k.kind.0, 4 | 5) { k.kind.0 } else { 0 };
    let kinds = family(a) == family(b) && (a.kind.0 != 5 || a.kind.1 == b.kind.1);
    let infl = a.kind.0 != 5 || (close(a.infl.0, b.infl.0) && close(a.infl.1, b.infl.1));
    (a.t - b.t).abs() <= tol && same_val(&a.v, &b.v) && kinds && infl
}

/// Whether FilmCraft's value (`fc`) is what was imported from Premiere (`pr`). Animated
/// parameters compare their keys only (Premiere's static value is then not used).
pub(crate) fn same(pr: &Canon, fc: &Canon, ctx: &Ctx) -> bool {
    if pr.keys.is_empty() != fc.keys.is_empty() {
        return false;
    }
    if pr.keys.is_empty() {
        return same_val(&pr.value, &fc.value);
    }
    pr.keys.len() == fc.keys.len() && pr.keys.iter().zip(&fc.keys).all(|(a, b)| same_key(a, b, ctx.tolerance()))
}

/// The value FilmCraft gets on import, or `None` where it keeps its own default (a centred
/// Position / Anchor Point, a 0 dB volume) so that untouched clips stay "auto".
pub(crate) fn import_param(m: &Mapping, ctx: &Ctx) -> Option<Param> {
    let c = decode(m.node, m.conv)?;
    if c.keys.is_empty() {
        let neutral = match (&c.value, m.conv) {
            (Val::P(x, y), Conv::FramePoint | Conv::SourcePoint) => close(*x, 0.5) && close(*y, 0.5),
            (Val::F(v), Conv::Db) => close(*v, UNITY_LEVEL),
            _ => false,
        };
        if neutral {
            return None;
        }
    }
    Some(to_param(&c, m.conv, ctx))
}

fn fmt_val(v: &Val) -> String {
    match v {
        Val::F(x) => num(*x),
        Val::P(x, y) => format!("{}:{}", num(*x), num(*y)),
        Val::B(b) => if *b { "true" } else { "false" }.to_string(),
        Val::C(c) => c.to_string(),
    }
}

/// New text for a Premiere parameter: its `StartKeyframe`, `Keyframes` (None = no keys) and
/// `CurrentValue`. Keys that match an original key keep its exact text.
pub(crate) struct ParamText {
    pub start_keyframe: String,
    pub keyframes: Option<String>,
    pub current: String,
}

/// A keyframe value as Premiere writes it: a float parameter's whole number with a trailing point
/// (`150.`, never `150`), a menu choice as a plain integer (`18`).
fn fmt_key_val(v: &Val, float: bool) -> String {
    match v {
        Val::F(x) if float && x.is_finite() && *x == x.round() && x.abs() < 1e15 => format!("{}.", *x as i64),
        other => fmt_val(other),
    }
}

/// Whether a parameter holds a float (Premiere writes its keyframe values with a point): its
/// original value says so, else its class (the float and anti-flicker sliders).
fn is_float_param(original: Node<'_, '_>) -> bool {
    match child_text(original, "StartKeyframe").and_then(|s| s.split(',').nth(1)) {
        Some(v) => v.contains('.') || v.contains('e'),
        None => original.attribute("ClassID").is_some_and(|c| c.starts_with("fe47129e") || c.starts_with("a4ff2d6e")),
    }
}

pub(crate) fn encode(original: Node<'_, '_>, pr: Option<&Canon>, fc: &Canon, ctx: &Ctx) -> ParamText {
    encode_as(child_text(original, "StartKeyframe"), is_float_param(original), speed_unit(original), pr, fc, ctx)
}

/// [`encode`] for a float parameter the document does not have yet (no text of its own to keep).
pub(crate) fn encode_new(fc: &Canon, ctx: &Ctx) -> ParamText {
    encode_as(None, true, 1.0, None, fc, ctx)
}

fn encode_as(start_keyframe: Option<&str>, float: bool, unit: f64, pr: Option<&Canon>, fc: &Canon, ctx: &Ctx) -> ParamText {
    let value = fc.keys.first().map(|k| &k.v).unwrap_or(&fc.value);
    let start = match start_keyframe {
        Some(s) => {
            let mut f: Vec<String> = s.split(',').map(str::to_string).collect();
            if let Some(slot) = f.get_mut(1) {
                *slot = fmt_key_val(value, float);
            }
            f.join(",")
        }
        // (a point's with its spatial part, as Premiere writes it)
        None if matches!(value, Val::P(..)) => format!("{STATIC_TIME},{},0,0,0,0,0,0,5,4,0,0,0,0", fmt_key_val(value, float)),
        None => format!("{STATIC_TIME},{},0,0,0,0,0,0", fmt_key_val(value, float)),
    };
    // a point keyframe goes on with its spatial part, as the static value's: without it Premiere
    // Pro 2027 holds the first keyframe's value (measured: Position keyframes written with the
    // temporal fields only played as a still). Its tangents are zero: a straight path, as
    // FilmCraft moves a point
    let spatial = matches!(value, Val::P(..)).then(|| {
        start_keyframe
            .map(|s| s.split(',').collect::<Vec<_>>())
            .filter(|f| f.len() >= 14)
            .and_then(|f| Some(format!(",{},{},0,0,0,0", f.get(8)?.trim(), f.get(9)?.trim())))
            .unwrap_or_else(|| ",5,4,0,0,0,0".to_string())
    });
    let keyframes = (!fc.keys.is_empty()).then(|| {
        let mut s = String::new();
        for (i, k) in fc.keys.iter().enumerate() {
            let reuse = pr.and_then(|pr| pr.keys.iter().find(|o| same_key(o, k, ctx.tolerance()))).and_then(|o| o.raw.clone());
            // the handles' speeds, from their slopes on the segments either side (none: flat)
            let speed = |slope: Option<f64>, a: Option<&Key>, b: Option<&Key>| match (slope, a, b) {
                (Some(m), Some(a), Some(b)) => segment_speed(m, unit, a, b),
                _ => 0.0,
            };
            let before = i.checked_sub(1).and_then(|j| fc.keys.get(j));
            let (s_in, s_out) = (speed(k.slope.0, before, Some(k)), speed(k.slope.1, Some(k), fc.keys.get(i + 1)));
            // a slope is relative to its segment, a stored speed absolute: when a neighbouring key
            // moved, the unchanged key's text no longer holds its speed
            let reuse = reuse.filter(|raw| {
                let f: Vec<&str> = raw.split(',').collect();
                let stored = |i: usize| f.get(i).and_then(|x| x.trim().parse::<f64>().ok()).unwrap_or(0.0);
                let holds = |slope: Option<f64>, i: usize, want: f64| slope.is_none() || (stored(i).abs() - want.abs()).abs() <= 1e-6 * want.abs().max(1.0);
                holds(k.slope.0, 4, s_in) && holds(k.slope.1, 6, s_out)
            });
            match reuse {
                Some(raw) => s.push_str(&raw),
                None => s.push_str(&format!(
                    "{},{},{},{},{},{},{},{}",
                    k.t,
                    fmt_key_val(&k.v, float),
                    k.kind.0,
                    k.kind.1,
                    num(s_in),
                    num(k.infl.0),
                    num(s_out),
                    num(k.infl.1)
                )),
            }
            if let Some(sp) = spatial.as_deref().filter(|_| s.rsplit(';').next().is_some_and(|last| last.split(',').count() < 14)) {
                s.push_str(sp);
            }
            s.push(';');
        }
        s
    });
    ParamText { start_keyframe: start, keyframes, current: fmt_val(value) }
}

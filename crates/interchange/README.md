# filmcraft-interchange

Timeline interchange for FilmCraft: CMX 3600 EDL, Final Cut Pro 7 XML (xmeml), FCPXML,
OpenTimelineIO, AAF and OMF import and export, plus Avid ALE import and Premiere Pro projects
(`.prproj`: import, write-back, and new projects). Layer L2: no file I/O; media
references are strings and audio essence is supplied by the caller (the engine).

## Specifications

Clean-room: written from public specifications only. The AAF SDK, pyaaf2, the OMF Toolkit and
other implementations were not consulted. Where a specification leaves a layout open (how a
nested sequence is written, how several video tracks share a slot), what Premiere Pro does was
read off files it exports, never from the application itself.

| Format | Document | Edition | Used for |
|---|---|---|---|
| AAF | AMWA *AAF Object Specification* | v1.1 (2005) | classes, properties (ids shared with SMPTE ST 377-1 local tags), mob / slot / segment model, sequences and transitions, operation groups, parameters, definitions, descriptors, locators, essence data |
| AAF | AMWA *AAF Low-Level Container Specification* | v1.0.1 | objects as structured storages, `properties` streams, stored forms, strong / weak reference collections and their index streams, `referenced properties` |
| AAF | AMWA *AAF Edit Protocol* | v1.0 (AMWA AS-01) | top-level composition, mob chains (composition → master → file → physical source), operation definitions (dissolve, fade to black, audio gain / dissolve), usage codes |
| AAF | SMPTE RP 224 / RP 210 registers | — | data definition, class and type labels |
| AAF | Microsoft [MS-CFB] | rev. 10.0 | the container, see [`filmcraft-cfb`](../cfb/README.md) |
| OMF | Avid *OMF Interchange Specification* | Version 2.0 (1997) | classes (`HEAD`, `CMOB`, `MMOB`, `SMOB`, `MSLT`, `TRKD`, `SEQU`, `SCLP`, `FILL`, `TRAN`, `EFFE`, `ESLT`, `CVAL`, `VVAL`, `TCCP`, `WAVD`, `AIFD`, `WAVE`, `AIFC`, locators), property and type names |
| OMF | Apple *Bento Specification* | revision 1.0d5 | container label, TOC encoding, objects / properties / types, references |
| WAVE / AIFF | Microsoft RIFF WAVE; Apple AIFF 1.3 | — | embedded and separate audio files |
| FCPXML | Apple [FCPXML Document Type Definition](https://developer.apple.com/documentation/professional-video-applications/document-type-definition) | 1.10 (2021) | standalone `video` asset references, source selection and clip timing |

The other formats' editions are listed in the module docs (`edl`, `fcp7`, `fcpxml`, `otio`, `ale`).

**Invariant — Unicode media URLs:** file URL prefix probes must not panic when their byte boundary
falls inside a UTF-8 character. Timeline importers use the shared converter; `tests/it/file_urls.rs`
checks expected Unicode paths through the public converter, resolver and EDL importer.

## Absurd frame rates and start timecodes

Importers accept frame rates up to 1 000 000 per second (above video rates and PCM audio sample
rates such as 192 000 Hz, which OTIO uses as a rate). An FCP7 `timebase` is clamped to it and an OTIO rate beyond it
uses the default, each with a warning (DSD audio at 2.8 or 5.6 MHz is beyond it, so an OTIO DSD clip is retimed at
the default rate and reported). An OTIO sequence takes its rate from the global start time or the first item at
a rate a sequence can run at (at most 1000 fps): a gap or clip at a sample rate such as 48 000 keeps its exact time
but does not set it (`tests/it/otio.rs`). Also, a sequence
or media rate beyond it (an FCPXML `frameDuration` of `1/9223372036854775807s`) is reset to the
default with a warning: such a rate overflowed the frame arithmetic of every export. Sequence and
media start timecodes beyond 360 000 000 000 frames are reset the same way. Covered by
`tests/it/rates.rs` (including the warnings), `src/common.rs` (`rates`) and `tests/it/fcp7.rs` (`absurd_start_timecode_is_bounded`).

## AAF and OMF

`comp` holds a format-neutral mob-style model (compositions of slots whose sequences of fillers,
source clips and overlapping transitions reference media through master and file source mobs).
`aaf` and `omf` serialise it; both import back into the same model and from there into FilmCraft
sequences and media. Mapping details (what each FilmCraft feature becomes) are in the `aaf` and
`omf` module docs. Times are kept in ticks in the model; compositions use the sequence frame rate
for picture and the sample rate for sound slots, so audio edits are sample-exact.

Embedded / consolidated audio (`essence`): `audio_needs` lists the media ranges an export
references (per media item or per clip, with handles); the engine decodes or renders them and
passes `AudioEssence` (embedded PCM or a written file) back in `MediaOptions`.

Not represented: speed changes and frame holds (exported at 100 % with a report entry),
graphics and synthetic media (gaps), video effects other than transitions, clip
markers (written to the master mob, so they come back as media markers), OMF video and markers.

## FCPXML standalone video

Asset-backed `video` elements import as picture-only clips, including Final Cut slideshows whose
still-image assets have zero duration. Clip durations, source times, media paths, connected lanes,
adjustments, markers and transitions use the existing timeline import mapping. The engine links
available images and exposes missing paths through Link Media; saving and reopening preserves them.
Effect-backed generators and video sources other than the default `srcID="1"` are skipped with a
warning.

## Nested sequences

For the formats Premiere Pro exports (FCP7 XML, OTIO, EDL, AAF, OMF) a nested sequence is written
the way Premiere Pro 26.5.2 writes it, as seen in the files it exports for a sequence with a nest.
Premiere Pro does not write FCPXML.

| Format | Written as | On import into FilmCraft |
|---|---|---|
| FCP7 XML | a clip item holding the nested `<sequence>` (by id after the first use) | a sequence the clips use |
| FCPXML | a `ref-clip` to a `media` resource holding the sequence | a sequence the clips use |
| OTIO | a `Stack` inside the track | a sequence the clips use |
| EDL | one event: reel `AX` in every reel mode, the nested sequence's name as the clip name, its own time as source timecode (the report says the nest's edit is not in the EDL) | an ordinary clip of that name |
| AAF | a composition mob of its own (not tagged top-level); the nest's clips are source clips that point at it, at its first track of their kind. With embedded or consolidated audio the media inside the nest is prepared too (`NestNeeds::Inside`) | a sequence the clips use, read once however many clips use it |
| OMF | the nested sequence's sound, mixed by the engine with what is on the clip (`NestNeeds::Render`), as one clip named after the sequence. Without that essence: a gap, and the report names the sequence | media in the document |

A sequence that claims to be inside itself (a damaged project or file) is a gap with a report
entry in both directions; nothing recurses without a bound.

The AAF reader also accepts Premiere Pro's layout of a composition: all video tracks in ONE slot
(a nested scope with a segment per track, lowest first), and "top-level" tagged on nested
compositions too (the top-level ones are those no other composition uses).

## Graphics and adjustment layers

No format here has an equivalent of a FilmCraft graphic (title) clip or an adjustment layer, and
none of the exports brings one back. Each such clip is named in the export `Report` as a warning
(`graphic clip "Title" at frame 48 …`, one line per clip), with what was written instead:

| Format | Written as | On import into FilmCraft |
|---|---|---|
| FCP7 XML | a clip item without media (its layers as FilmCraft filter ids) | not read back; the import report names the skipped clip item |
| FCPXML | a gap on V1; left out on other tracks (a gap exists only in the primary storyline) | not read back |
| OTIO | a clip with a `MissingReference` (effects in the `filmcraft` metadata) | offline media |
| EDL | an ordinary event with the reel the reel mode gives | an ordinary clip |
| AAF | a gap | nothing |

OMF carries no video at all.

## Premiere Pro projects (`.prproj`)

Import (`prproj`), write-back into the project they came from (`prproj_write`), and new projects
for FilmCraft projects that did not come from Premiere (`prproj_new`). There is no
published specification; like the Premiere-exported XML layouts above, everything was read off
project files saved by Premiere Pro, never from the application. The observations come from 461
projects saved by Premiere Pro 2025–2026 (1 to 230 media files, up to ~4 000 clips each), which
also form the regression corpus (`examples/prproj_corpus.rs`, run against local projects; never
committed).

### Format

- A gzip member (RFC 1952, deflate per RFC 1951; inflated and written with `miniz_oxide`) holding
  UTF-8 XML whose root is `<PremiereData Version="3">`. Hand-made files may be plain XML.
- The root's children are a flat object table. Objects carry `ObjectID` (integer) or `ObjectUID`
  (UUID) and point at each other with `ObjectRef` / `ObjectURef`. Nested elements can reuse ids in
  private namespaces (a `Project`'s view state has its own `ObjectID="1"`), so only the root's
  children are indexed. Some opaque data is stored once and referenced by `BinaryHash`.
- Times are ticks at 254 016 000 000 per second, the same unit as `Tick`. Frame rates are ticks per
  frame (`8467200000` = 30 fps, `10594584000` = 23.976); audio rates ticks per sample (`5292000`
  = 48 kHz). `-91445760000000000` in a `StartKeyframe` means "no time" (a static value).
- Bins: `RootProjectItem` → `ProjectItemContainer/Items` → `BinProjectItem` (recursive) or
  `ClipProjectItem` → `MasterClip` → `Clips` → `VideoClip`/`AudioClip` → `Clip/Source` →
  `VideoMediaSource`/`AudioMediaSource` (`MediaSource/Media`) or `VideoSequenceSource`
  (`SequenceSource/Sequence`). A sequence is a `ClipProjectItem` whose clip source is a sequence.
  Several `Media` objects can stand for one file; FilmCraft makes one item of them.
- `Media`: `FilePath` / `ActualMediaFilePath` (absolute, as saved) and `RelativePath` (to the
  project, `\`-separated, sometimes nonsense such as `..\..\G:\…`). Import uses a plain relative
  path against the project's folder, else the absolute path; missing files come in offline.
- `Sequence/TrackGroups/TrackGroup/Second` → `VideoTrackGroup` / `AudioTrackGroup`
  (`TrackGroup/Tracks/Track[@Index]`, `TrackGroup/FrameRate`, `NextTrackID`, `FrameRect`,
  `PreviewItems` = cached renders) → `VideoClipTrack` / `AudioClipTrack` →
  `ClipTrack/ClipItems/TrackItems` and `ClipTrack/TransitionItems/TrackItems`. Premiere allows
  clips to overlap on a track; FilmCraft cannot, so the importer moves such a clip to a free track.
- `VideoTrackGroup/PixelAspectRatio` (`n,d`; absent in most sequences) is the sequence's pixel
  aspect ratio. Premiere's D1/DV PAL ratio, `768,702` (1.0940), is what it gives a file whose
  pixels are flagged 16:15, and such a clip fills a sequence made for it pixel for pixel; FilmCraft
  takes a file's ratio from the file, so `768,702` is read as 16:15. (It was not read at all: such
  a clip came in 6.7 % too wide, in a sequence of square pixels.)
- A `FrameRate` is the frame's length in whole ticks. A rate whose frame is not a whole number of
  ticks is cut short (2997/100 fps: 8 475 675 675), and a clip Premiere measures at an odd rate
  has an odd length (a stock clip in a project Premiere Pro 2027 saved: 8 475 650 266, 29.970 09
  fps). Read back exactly these are rates with ten- and eleven-digit terms; the second is one no
  sequence can have, and the project did not open. The length is read as the simplest rate whose
  frame, cut to whole ticks, is that length (2997/100; 760 521/25 376).
- A clip: `ClipTrackItem/TrackItem/Start` (absent = 0) and `End`; `SubClip` (`Name`,
  `MasterClip`) → `Clip` → `Clip/InPoint`, `OutPoint`, optional `PlaybackSpeed` (negative =
  reversed); `FrameHold` = 4 with `FrameHoldStart` (media ticks) is a hold on that frame.
  `HeadTransition` / `TailTransition` point at the transitions over the clip's start / end.
  Linked clips are `Link` objects listed in `Sequence/PersistentGroupContainer/LinkContainer`.
- Labels: a clip object's `Clip/Node/Properties/asl.clip.label.name` (`BE.Prefs.LabelColors.N`,
  N in the order of FilmCraft's `Label::ALL`) and `asl.clip.label.color` (R + G·256 + B·65536).
  The Project panel shows a `ClipProjectItem`'s own Label column,
  `ProjectItem/Node/Properties/Column.PropertyText.Label` (same names), which can differ from its
  master clip's; both are read (the column first) and written.
- Effects: `ClipTrackItem/ComponentOwner/Components` → component chain → components (video:
  `Component/DisplayName`, `MatchName`; audio: `AudioComponent/Component`, `FilterMatchName`) →
  `…ComponentParam` objects with `Name`, `StartKeyframe` (`time,value,…`) and `Keyframes`
  (`time,value,f2,f3,in speed,in influence,out speed,out influence;` repeated).
  **Keyframe times are source-media ticks** (checked on clips whose timeline and source positions
  differ), as FilmCraft's are: they are read and written unchanged. (Until Round 4 they were
  converted to `(t − InPoint) / speed`, which FilmCraft then played at media time: every keyed
  clip with an In point sat at its last value.) `f2` = 0 linear, 5 Bézier, with `f3`
  = 0 Bézier, 2 auto Bézier, 4 continuous Bézier (observed on ~500 000 keys). Points are `x:y`
  normalised to the frame (Position) or the source (Anchor Point). Motion is `AE.ADBE Motion` (its
  one boolean, Uniform Scale, has no name; Premiere 25+ adds Crop Left / Top / Right / Bottom,
  ParameterID 8–11, % of the source), Opacity `AE.ADBE Opacity`. Opacity has two parameters
  named Blend Mode: ParameterID 2 holds the mode's code (menu order Normal, Dissolve, Darken… →
  18, 6, 3, 17, 1, 13, 4, 11, 22, 2, 14, 12, 19, 23, 8, 24, 15, 20, 9, 5, 7, 25, 26, 10, 21, 0,
  16), ParameterID 3 its menu position counting the five separators; older projects leave the
  second stale, so the first is read (measured in Premiere 26.5). Effect colours have no alpha
  (some projects save it as 0); they are read opaque. Clip volume is the
  `Internal Volume …` component's `Level`, linear gain where `0.177828` (the value on every untouched
  clip) is 0 dB: `dB = 20·log10(level / 0.177828)` (an observed convention). A clip can carry a second
  Motion / Opacity / volume; only the first maps. Premiere plays Level keyframes linearly in that
  linear gain, not in dB (halfway along 0 → −20 dB is −5.2 dB).
- Keyframes play only while a video parameter's stopwatch is on, `IsTimeVarying` true: with it
  off (absent or false) Premiere keeps `Keyframes` in the file but plays the `StartKeyframe` value.
  Audio parameters never write the flag, and their keyframes always play. Key codes (`f2`, `f3`):
  `4, 0` is Hold. Bézier speeds (`f4`, `f6`) are in the value's units per second (Motion's Scale in
  tenths); with the influences (`f5`, `f7`) they are After Effects' temporal handles, so a key
  whose speed is the straight line's plays linear (Round 5 B6).
- Audio effect settings are all saved 0…1, and a setting at 1 is saved with **no value** (no
  `StartKeyframe` and no `CurrentValue`; parameter class `a714635e-…`). Scales measured in
  Premiere 26.5 are in `prproj_fx::AUDIO_PARAMS`. Dynamics Processing's transfer curve is
  `Number of X/Y Pairs` (n·7) points `Location1…7` → `Value1…7`, both in dB = 100·n − 100; one that
  is the identity line up to a knee and straight above it comes in as a threshold / ratio
  compressor, with `Peak/RMS` (1 Peak, 0 RMS) and Output Gain (96·n − 48 dB).
- An audio effect keeps its settings twice: as the component's parameters, and as the effect's
  own state in the component's `OpaqueData`. **Premiere plays the state**: a setting written into
  the parameters alone shows in no render (Premiere Pro 27.0: Amplify +6 dB written that way
  played at 0 dB). The writer keeps the state in step with the parameters it writes
  (`prproj_fx::param_list`, `binary_state`). As Premiere Pro 2027 saves it, the state is one of:
  - nothing, or a property list naming a factory preset (`FactoryPreset` `(Default)`): an effect
    never changed. Writing a setting replaces it with the next form.
  - a property list (`prop.map` version 4) whose `ParamList` is an array of floats, one per
    parameter after Bypass, in order, each the parameter's own 0…1 (one saved with no value is
    1), then `Type` 0 and `Version` 1 (Amplify, Parametric Equalizer, Hard Limiter, Studio
    Reverb, Tube-modeled Compressor, Bandpass, Notch Filter, Dynamics Processing).
  - binary: a byte, `" nafetS"`, a 32-bit count, then one little-endian float per parameter
    after Bypass, in the effect's own units (DeEsser: −30 dB, 100 ms, 5000 Hz…; Single-band and
    Multiband Compressor) or, in DeReverb's, the parameters' 0…1 (Amount 40 % is 0.4; it has one
    more float at the end).
  - binary, Dynamics: the number of parameters as 32 bits, then each parameter after Bypass in
    order: a switch (`… Enabled`) as one byte, any other as a float in its own units.

  The state's `BinaryHash` is the title payloads' (28 hex digits, then length + 12). Which units
  a binary state holds is read from the state itself, and a changed value is only written where
  the state agreed with the parameter it replaces; otherwise the writer reports that Premiere
  keeps its own settings. Simple effects (Bass, Treble, Highpass, Lowpass, Delay) have no state:
  Premiere plays their parameters.
- Bandpass's `Q` is 0.1 + 9.9·n² (2.575 at its default 0.5), as its `Cutoff` is a square law.
  DeEsser's scales (Threshold −80·(1 − n) dB, Center Frequency 500 + 11 500·n Hz, Bandwidth
  100 + 7 400·n Hz, Mode 1 Multiband) are written back as they are read.
- Pan and the mixer: a clip's pan is its own `AudioClipTrackItem/Panner` → `StereoToStereoPanProcessor`
  (parameter `Balance`) or `MonoToStereoPanProcessor` (`Pan`), both 0…1 with the centre at 0.5 and
  `IsInverted` true; a clip whose pan was never changed has no `Panner`. Each `AudioClipTrack`'s
  `AudioTrack` has the track's chain (`ComponentOwner/Components` → an `AudioFader` with `Volume`,
  linear, 1 = 0 dB, and `Mute`) and its `Panner`; `AudioTrack/ChannelType` 0 is a mono track (stereo
  tracks write none). The Mix is the audio group's `MasterTrack` → `AudioMixTrack`, laid out the
  same way. Premiere pans a mono clip on a stereo track with the −3 dB constant-power law (Round 5
  B3), as FilmCraft now does. A clip's panner has component id 4294967040 (a track's 4294967280)
  and its parameter writes `IsTimeVarying` false while it holds one value; as every audio setting
  at the top of its range, +100 is saved with no value. FilmCraft writes a clip's pan this way:
  into the clip's panner where it has one, else in a new one once the pan leaves the centre.
- Track automation: a fader's `Volume` keeps its keyframes like any parameter (`StartKeyframe`,
  `CurrentValue`, `Keyframes`), at sequence times, as linear gains (0 is silence). FilmCraft reads
  them into the track's volume lane and writes that lane into a new project's faders. Between
  keyframes Premiere Pro 2027 moves the fader's travel in a straight line, for a track's fader
  and a clip's Level alike (`filmcraft_render::fader`). Pan, mute and send automation and the
  Mix's own are not read or written (the first value is).
- Versions: Premiere Pro 2027 (27.0) saves `Project` 46, `Clip` 19 and `Media` 31 where 26.x
  saved 45, 18 and 30; what FilmCraft writes into them is the same. A new project is stamped
  with 2027's (stamped with the older ones, 2027 asks to convert it into a copy first); objects
  added to a project opened from Premiere take that document's own (`prproj_new::Versions`).
- Clip ▸ Video Options ▸ Scale to Frame Size is `ScaleToFramePolicy` 1 on the track item's clip.
- Other effects map onto the FilmCraft effect of the same name (`Gaussian Blur (Legacy)` →
  Gaussian Blur): their numeric, angle, boolean and point parameters by name. A name an effect
  uses for several parameters (Lumetri's "Intensity") is not mapped. Choices, colours and the rest
  are listed in the import report and left as they are.
- Titles (graphics made in Premiere's timeline): the clip's "media" has no file (`FilePath` is a
  type code, `ImplementationID` `42008e7a-…`, a still `VideoStream` whose `FrameRect` is the
  canvas) and becomes a FilmCraft graphic item; each `AE.ADBE Text` component becomes a text
  layer. Its `Source Text` value (`StartKeyframeValue`, base64, often stored once under its
  `BinaryHash`) is an 8-byte length, the marker `44 33 22 11` and a FlatBuffers buffer; the fields
  read are listed in `prproj_text.rs` (text runs, font PostScript names, paragraph box and
  alignment, font size, fill and stroke colours as bytes that are 255 unless stored, stroke width).
  Premiere measures a text layer from the top-left corner of its text, so these layers get
  FilmCraft's "Origin at Top Left". Checked against a frame of a video Premiere exported (white
  "50" with a 26-pixel black stroke, centred in its box). Not read: shadows, backgrounds,
  gradients, per-character styles. Writing back keeps Premiere's title (its text and formatting
  are reported when changed in FilmCraft; position, scale, rotation and opacity are written).
- Effect masks (Premiere 25–26): each mask is an `AE.ADBE AEMask2` component in its effect's
  `SubComponents` (on Opacity, Gaussian Blur, Tint, Invert, …), parameters found by `ParameterID`:
  7 Path (binary: `u32` 2, `u32` 1, `u8` 0x56, `u32` the bytes after it (28 n + 9), `u32` 2, `u32`
  n, then n × (`u32` 1 smooth / 0 corner, `f32` x, y, in-handle x, y, out-handle x, y, normalised
  to the source frame), `u8` 1; an empty mask is `2, 0`; keyframes `time,base64;…`; Premiere 2027
  drops a path whose byte count is wrong), 9 Position / 10 Anchor Point (normalised),
  26 / 27 Scale Height / Width (%), 12 Rotation, 14 Feather and 16 Expansion (source pixels), 15
  Opacity (%), 17 Inverted, 21 Blend Mode (only 0 seen), 22 Type (0 / 3 free-form, 1 ellipse, 2
  rectangle, 4 Object Mask). A vertex is drawn at `Position + Rotation · Scale · (v − Anchor)`;
  the import applies that transform to the path at every keyframe time. Object Masks (Premiere's
  automatic subject masks) have no path and are reported. Read from 6 625 masks in 67 projects;
  a masked legacy Gaussian Blur checked against a Premiere export (only the masked text blurred).
  A clip's own masks (Premiere 2027's "Unassigned Masks") are `AE.ADBE AEMask2` components too,
  in the clip's `SelectionComponents` chain, with `ID` and `Intrinsic` in their `Component`; an
  effect's never have them. Writing back writes Feather, Opacity, Expansion and Inverted, a
  changed shape (as its path, the mask's transform reset), and masks added or removed in
  FilmCraft: an added mask is a copy of an effect-held, non-Object mask of the project (else of
  one from another Premiere project, borrowed like an effect layout) with FilmCraft's settings and
  a tracker UUID of its own; a copy of a clip's own mask stays unassigned in Premiere 2027 (the
  clip vanishes under Opacity). Checked against Premiere 2027 renders of 17 masked clips.
  `prproj_mask.rs`.
- Gaussian Blur (Legacy): Premiere's Blurriness is about 0.285 × Blurriness pixels of Gaussian σ
  in linear light (Blurriness 30 = σ 8.54 px, fitted to a Premiere export; a gamma-space blur fits
  60 times worse), which FilmCraft's Gaussian Blur now uses. Confirmed by a calibration render
  (Blurriness 10 → σ 2.96 px, 60 → 17.5 px).
- Gaussian Blur (the current one, `AE.Impact_Blur_FX`): a Gaussian in linear light with
  σ ≈ 1.624 × Amount px (calibration render: Amount 2, 5, 20, 50 → σ 3.37, 8.24, 32.9, 81.0).
- Mask Feather: a Gaussian blur of the hard (expanded) mask, σ = 0.362 × Feather px (calibration
  render: ellipse Feather 60 and rectangle Feather 20, rms error under 0.5/255; a linear or
  smoothstep ramp fits 4–9 times worse). Premiere Pro 2027's renders of rectangle, ellipse and
  triangle masks show it is a blur, not a falloff over the distance to the edge: a square corner
  falls to a quarter (66/255 at Feather 50) and a wide feather pulls a curve's edge in (ellipse
  Feather 200: largest difference 28 → 5 levels). Shape, expansion, rotation, scale and inversion
  matched the render to within 0.02/255 on average.
- Synthetic media (`ImplementationID` `42008e7a-…`, `FilePath` a four-character code): `COLR`
  Color Matte (colour = the first three bytes of `ImporterPrefs`, R G B — confirmed: FF8000 is
  stored `FF 80 00 00 01 00 00 00` and renders 255,128,0), `BLAK` Black Video,
  `BARS` Bars and Tone, `TRNV` Transparent Video become FilmCraft's generators; a master clip with
  `IsAdjustmentLayer` true (over a Black Video) becomes an adjustment layer; `GRFV` is a graphic
  (title).
- Markers: `Clip/MarkerOwner/Markers` (before `Clip/Source`) → `Markers` object (class
  `bee50706-…`) → `Markers/Marker` (`First` = GUID, `Second` → `Marker` object with a
  `DVAMarker` JSON value: `mStartTime.ticks`, `mDuration.ticks`, `mName`, `mComment`, `mType`).
  Markers on a media master clip are source markers; on a sequence's master clip, sequence markers.
- Transitions: `VideoTransitionTrackItem` / `AudioTransitionTrackItem` → `TransitionTrackItem`
  (`TrackItem/Start`, `End`, `Alignment` — the cut, from the start — `DisplayName`,
  `HasOutgoingClip`, `HasIncomingClip`); joined to the clips whose edges fall inside its range on
  the sides it has. Premiere's fade handles (the drag at an audio clip's top corner) save a
  one-sided **Custom Fade**: no effect component, `MatchName` "Custom Fade", and
  `FadeShapeValue` −100…100 (the curve's bend; every one of 422 in the user's projects carries
  one). Such a fade can run a frame past its clip; `Alignment` (0 or the duration) says which
  edge it belongs to. It is FilmCraft's clip fade (`custom_fade`), written back with its shape;
  new ones are built from scratch when the project has none to copy. `FadeShapeType` 0 is the
  Linear family (absent: Cosine). Measured gains: Cosine `u = 1 − (1 − t)^(10^(−s/100))`,
  `g = (1 + cos πu) / 2`; Linear `a = −v/10`, `g = (e^(−at) − e^(−a)) / (1 − e^(−a))`; Constant
  Power is Cosine 19, Constant Gain Linear 0, Exponential Fade Linear −35, a fade-in the mirror
  of the fade-out (Round 5 B1).

### Writing back

A project that came from Premiere is never regenerated: FilmCraft patches the one the sequences
came from, by byte range, so everything it did not change keeps its exact bytes (an unchanged project is written back
byte-identical: 455 of the 455 readable corpus projects). Every clip remembers its Premiere track
item (`TrackItem::origin`); media and sequence items their UIDs (`premiere.media`,
`premiere.sequence` metadata). The engine keeps a copy of each opened project so the version that
was opened is the one patched.

- Track clip lists are rewritten in timeline order. A clip from Premiere reuses its track item, so
  every effect and setting FilmCraft does not model survives. A second clip from the same origin
  (split, copy) becomes a copy of that track item and of the objects it owns (sub-clip, clip,
  component chain, components, parameters, channel content), with new ids, `ClipID`s and UUIDs.
  A clip without an origin copies a clip of the same media and gets FilmCraft's settings.
- Media Premiere does not have is added by copying an asset of the same file type (same importer)
  and pointing it at the file: paths (FilmCraft's mapped onto the project's drive letters, learned
  from media both know; a relative path from the new project), title, file key, durations, frame
  size and rate; cached peak/conform files and file history are dropped.
- Timing (`Start`, `End`, `InPoint`, `OutPoint`, `PlaybackSpeed`), frame holds and names are
  written where they changed. Parameters are compared in Premiere's terms (source-time keys,
  normalised points, linear gain) and rewritten only where they differ, so a trim does not touch
  source-timed keys; unchanged keys keep their exact text. Effects removed in FilmCraft are taken
  off; an effect added in FilmCraft copies a component of the same effect elsewhere in the project
(reported when there is none).
- Clips and transitions FilmCraft never imported (sources it does not understand, transitions
  joined to no clip or only to such clips) are kept where they are. A clip the importer moved off its track because it
  overlapped another goes back to its track while its timing is unchanged.
- Transitions follow their clips; new ones copy a transition of the same name in the project, and
  the clips they join get `HeadTransition` / `TailTransition`. Links are rebuilt (links FilmCraft
  cannot express, such as one-clip links, are kept). Markers that match keep their GUIDs; a
  sequence or media without a marker list gets one. Extra tracks copy the last track with the
  mixer objects it owns. Cached renders of edited sequences are dropped. A nested sequence's own
  length follows its new end.
- Before anything is returned the result must parse, have unique ids, resolve every
  `ObjectRef` / `ObjectURef` / `BinaryHash` the original resolved, and import back into exactly
  the clips FilmCraft wrote. Otherwise the export is an error, never a file.

### New projects

A FilmCraft project that did not come from Premiere becomes a new `.prproj` (`prproj_new`):

- A *seed* document is built with the objects a project saved by Premiere has before any clip is
  placed, laid out as observed: the project and its settings objects (`ProjectSettings`, five
  `CompileSettings`, scratch disks, ingest, workspace), the root bin (`Node/ID` 1000000) and bins,
  and per media file a `ClipProjectItem` → `MasterClip` (logging info, a default audio component
  chain, a `VideoClip` and/or `AudioClip`, audio channel groups) → `VideoMediaSource` /
  `AudioMediaSource` → `Media` (`FilePath` / `ActualMediaFilePath` in the Premiere machine's
  terms, `RelativePath` from the project's folder, importer `1fa18bfa-…`, a new `FileKey`; stills
  `Infinite`, `IsStill`, 12-hour length) with its `VideoStream` / `AudioStream`. Mono files keep
  mono clips (`[{"channellabel":0}]`, channel type 0); everything else is stereo.
- Per sequence: its master clip (an `AudioClip` and a `VideoClip` of `Audio`/`VideoSequenceSource`),
  the `Sequence` ("Custom" editing mode `9678af98-…`, its preview preset, work area), an empty
  `LinkContainer`, the video, audio and data track groups, one `VideoClipTrack` per video track and
  one `AudioClipTrack` per audio track (each with a fader + meter chain and a stereo panner at
  0.5), and the master `AudioMixTrack` (fader, meter, default panner, an inlet listing the tracks;
  audio track ids start at 2, the master is 1). Track faders hold the track volume, linear with 1.0
  = 0 dB (upper bound 5.6234 = +15 dB), as observed.
- For each media file and nested sequence a sequence uses, a *template* clip per kind of track:
  a `VideoClipTrackItem` with explicit `AE.ADBE Motion` (11 parameters, with its private data) and
  `AE.ADBE Opacity` components, or an `AudioClipTrackItem` with `Internal Volume Stereo` +
  `Internal Channel Volume Stereo` (Bypass, Left, Right and 30 more levels) or `Internal Volume
  Mono`. (Clips Premiere places itself carry no components and `DefaultMotion` / `DefaultVol`;
  explicit ones are what it saves once a value changes, and what the writer can set.)
- Effects and transitions need Premiere's own layout of their component. They are borrowed from
  Premiere projects the user opened in FilmCraft (the kept copies): one component per effect (with
  its parameters, renumbered, binary payloads inlined) or one transition track item per transition
  name. Only components all of whose settings FilmCraft maps are borrowed (group headings, an
  audio effect's processing state and a Bypass that is off hold no setting), so no value of the
  borrowed clip leaks in; a model without animation is preferred.
- `prproj_write::export` then writes the sequences into the seed exactly as into a project from
  Premiere (copies of the templates and borrowed layouts for every clip, timing, speed, holds,
  Motion / Opacity / volume, effects, transitions, links, markers) and verifies the result; the
  templates and borrowed layouts, which nothing refers to, are dropped last.
- Left out, and listed in the report: effects and transitions with no layout to borrow, graphics /
  titles, adjustment layers, generated media (clips of them), captions, submixes, track effects,
  mute and solo, pan / mute / send automation, time remapping, channel volume. (Masks are
  written, modelled on a mask from one of the user's Premiere projects.)
- Media paths: FilmCraft's local paths are written as the Premiere machine sees them, with the
  drive mapping the engine learns from the Premiere projects it has opened (a media path
  `L:\Editing\a.mp4` in one of them that exists here as `/mnt/LocalDisk/Editing/a.mp4` maps
  `/mnt/LocalDisk` to `L:`). Without one, the local path is written; Premiere then finds media kept
  with the project through `RelativePath`, or asks to locate it.

`examples/prproj_recreate.rs` re-creates every project of a corpus this way (as a FilmCraft
project, layouts borrowed from other projects of the corpus) and requires every sequence's clips
back: 85 of the 85 local projects with a sequence.

In the app the project is written by File ▸ Export ▸ Premiere Pro Project, and by File ▸ Save
(Ctrl+S) on a project opened from Premiere that was not saved as a FilmCraft project: Settings ▸
General ▸ Save a project opened from Premiere Pro chooses a `.prproj` beside the original (the
default; the first Save asks where, later ones write there), over the original, or a FilmCraft
project (`file.save {path?}`; engine
`interchange::save_as_premiere`). A Save there leaves the project saved (not dirty). Any other
project becomes a new Premiere project through File ▸ Export ▸ Premiere Pro Project or Save As /
Save a Copy with a `.prproj` name; after Save As, Save writes that file again
(`interchange::create_prproj`). No backup is left beside the project: a save is verified before
it is written, and written atomically, so one that fails leaves the file as it was (the original
as it was opened stays in the data folder's `Premiere Originals`).

## Tests

- `src/otio.rs` (unit tests): OTIO repeats a nested sequence for every use, so compound clips that each hold
  several uses of the next are exponential (a 3 KB FCPXML nested 12 deep made the export run for minutes and grow to
  gigabytes). After 25 000 clips written inside nested sequences the rest are gaps, with one warning; an ordinary
  project is far below that and unchanged.
- `tests/it/fcpxml.rs`: standalone still-image clips retain timing, media paths, markers and
  transitions; AV assets import picture only, including connected clips and adjustments;
  unsupported references and source selections report warnings without panicking. The engine's
  `interchange_auto_points_tests` also covers missing-image import, save/reopen, relink, undo/redo
  and rendered pixels throughout the clip, plus automatic linking when the image exists.
- `tests/it/aaf_omf.rs`: AAF round trips at 25, 29.97 DF, 23.976 and 59.94 DF (clips, gaps,
  two-sided and one-sided transitions, links, markers, start timecodes, constant and keyframed
  gain, media markers and timecode); 512-byte sectors; breakout to mono; embedded trimmed audio
  (sample data and source offsets); separate consolidated files with a video mixdown; OMF round
  trips with embedded audio, separate AIFF files and breakout; empty sequences; truncation and
  random corruption never panic. Nested sequences: AAF round trips as compositions (nests in
  nests, a nest used twice, another frame and sample rate, breakout to mono), OMF with the
  rendered sound, the audio needs of nests, a sequence inside itself.
- `src/fcpxml.rs` (unit tests): a `<format>` whose `frameDuration` has a zero or negative part (`100/0s`,
  `0/100s`, `-100/2500s`) gets the default frame rate and an `invalid frameDuration` warning in the report
  instead of a zero rate, which made the export divide by zero once the sequence had a start timecode or a marker.
- `tests/it/uncarried_clips.rs`: every format's export report names each graphic clip and adjustment
  layer once, as a warning; a sequence without them reports nothing; what a re-import gives back
  matches the report; the FCP7 XML import names a clip item whose file is not defined.
- `src/aaf/tests.rs`: written files checked against the required properties of every class
  written (Header, Identification, Mobs, slots, components, descriptors), weak references
  resolving into the dictionary, source clips resolving to mobs and slots, the Edit Protocol
  transition rules and sequence length arithmetic; every stored form round-trips through the
  container; a file rewritten into Premiere Pro's layout (video tracks as layers of one slot,
  nested compositions tagged top-level) reads back as the same edit.
- `src/common.rs` (`scaled_saturates`) and `tests/it/edl.rs`: a duration read from a file times an integral speed saturates
  instead of overflowing (an EDL with a record-out timecode of 2147483647 hours and an `M2` speed change panicked).
- `src/omf/tests.rs`: the Bento label and TOC, the required properties of every OMF class
  written, reference resolution, embedded WAVE data, sequence lengths in samples.

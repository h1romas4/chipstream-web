use chipstream::chip::{SoundChip, YmfmChip};

fn main() {
    let mut chip = YmfmChip::with_ym2612_variant(7_670_000, false, Default::default())
        .expect("failed to create YM2612");
    assert!(chip.sample_rate() > 0);
    let mut samples = vec![0; chip.channels() * 256];
    chip.generate(&mut samples)
        .expect("failed to generate YM2612 samples");
}

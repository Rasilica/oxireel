//! Encoder settings for one GOP, chosen from the motion between its first two frames.
use super::{
    Size, codec_error, gop_period,
    pattern::{MotionHint, Pattern},
};
use nanocodec::{Codec, EncoderConfig, FrameRate, ParamOverrides, StreamSignal};
use std::io;

/// 64x64 CTB, the block size the nanocodec HEVC backend's own tests use.
const BLOCK_LOG2: u8 = 6;

pub(super) fn config(
    (width, height): Size,
    fps: FrameRate,
    qp: u8,
    hint: MotionHint,
) -> io::Result<EncoderConfig> {
    let mut params = nanocodec::preset_params(Codec::Hevc, 1, "slow").map_err(codec_error)?;
    for (name, value) in [
        // Keep the scaling list and chroma offsets stable across GOPs.
        ("hevc.scaling_list", 0.0),
        ("hevc.chroma_qp_offset", 0.0),
        // Skip coarse walks on quiet blocks.
        ("analysis.predict_trigger", 1.0),
        ("analysis.predict_floor_per_sample", 2.0),
        // Recompute sample adaptive offsets on every picture and row.
        ("hevc.sao_stats_row_step", 1.0),
        ("hevc.sao_search_interval", 1.0),
        // Spend search time on smaller blocks only when quadrant
        // motion differs by >= 2 pixels and luma SAD drops >= 15%.
        ("planner.inter_floor_motion_gate", 2.0),
        ("planner.inter_floor_sad_ratio", 0.85),
        ("decision.winner_walk_steps", 2.0),
    ] {
        params.set(name, value);
    }
    tune(&mut params, hint, width.saturating_mul(height));
    Ok(EncoderConfig {
        codec: Codec::Hevc,
        width,
        height,
        frame_rate: fps,
        quantizer: u32::from(qp),
        intra_period: gop_period(fps),
        block_log2: BLOCK_LOG2,
        temporal_layers: 1,
        // A long GOP otherwise gives the first picture a large QP discount,
        // even when the clip ends before that extra detail can pay off.
        key_qp_offset: Some(hint.discount),
        signal: StreamSignal {
            timing: nanocodec::encoder::TimingSignal::Constant,
            ..Default::default()
        },
        params,
    })
}

fn tune(params: &mut ParamOverrides, hint: MotionHint, pixels: usize) {
    // A quiet opening pair can precede an expensive, textured GOP.
    // Bound the coefficient search by frame area, independent of motion.
    let two_paths = pixels <= 1280 * 720;
    params.set("quant.trellis_states", if two_paths { 2.0 } else { 1.0 });

    // At the middle key discount, protect detail inherited by later frames.
    // Leave pans and local motion on the original key/inter balance.
    let protect_key = hint.discount == 4 && matches!(hint.pattern, Pattern::Still | Pattern::Busy);
    params.set(
        "quant.trellis_key_lambda_scale",
        if protect_key { 0.7 } else { 1.0 },
    );

    // Both policies keep a short-term slot in the SPS. With refs.second=0
    // the unified plan offers it only on sufficiently fine cadence frames.
    let tiered = matches!(hint.pattern, Pattern::Still | Pattern::Pan);
    params.set("structure.unified", 1.0);
    params.set("refs.second", if tiered { 0.0 } else { 2.0 });

    // Don't walk away from an already winning skip vector on stable
    // backgrounds. Keep the extra comparison on coherent or busy motion.
    let stable = matches!(hint.pattern, Pattern::Still | Pattern::Local);
    params.set(
        "decision.winner_walk_keeps_skip",
        if stable { 1.0 } else { 0.0 },
    );
    params.set("decision.final_stage", if stable { 0.0 } else { 1.0 });
    // Keep the default refinement margin. A near-tie can win after
    // sub-pixel refinement, especially on small moving subjects.
    if !tiered {
        params.set("hevc.coarse_inter_intra", 0.0);
    }
    // Preserve the encoder's startup boost: weakening the first references
    // can propagate visible errors even when the first two frames are quiet.
    let lambda = match hint.pattern {
        Pattern::Still => 1.10,
        Pattern::Pan => 1.07,
        _ if hint.discount == 2 => 1.07,
        _ => 1.11,
    };
    params.set("hevc.lambda_scale", lambda);
}

#[cfg(test)]
mod tests {
    use super::{MotionHint, Pattern, config};
    use nanocodec::FrameRate;

    #[test]
    fn lean_limits_coefficient_search_and_preserves_stream_settings() {
        let fps = FrameRate { num: 25, den: 1 };
        for pattern in [Pattern::Still, Pattern::Local, Pattern::Pan, Pattern::Busy] {
            for (size, states) in [
                ((1280, 720), 2.0),
                ((720, 1280), 2.0),
                ((1280, 722), 1.0),
                ((3840, 2160), 1.0),
            ] {
                for qp in [0, 28, 51] {
                    let hint = MotionHint {
                        pattern,
                        discount: 4,
                    };
                    let cfg = config(size, fps, qp, hint).unwrap();
                    assert_eq!(cfg.params.get("quant.trellis_states"), Some(states));
                    assert_eq!(cfg.quantizer, u32::from(qp));
                    assert_eq!(cfg.key_qp_offset, Some(4));
                }
            }
        }
    }

    #[test]
    fn high_motion_gops_keep_secondary_trials_across_the_size_boundary() {
        let fps = FrameRate { num: 2, den: 1 };
        for (size, discount) in [((1280, 720), 2), ((1280, 736), 2), ((1280, 736), 4)] {
            let hint = MotionHint {
                pattern: Pattern::Busy,
                discount,
            };
            let cfg = config(size, fps, 28, hint).unwrap();
            assert_ne!(cfg.params.get("decision.second_reference"), Some(0.0));
            assert_eq!(cfg.params.get("refs.second"), Some(2.0));
        }
    }

    #[test]
    fn lean_reserves_key_detail_only_for_moderate_still_or_busy_motion() {
        let fps = FrameRate { num: 25, den: 1 };
        for pattern in [Pattern::Still, Pattern::Local, Pattern::Pan, Pattern::Busy] {
            for discount in [0, 2, 4, 6] {
                let hint = MotionHint { pattern, discount };
                let cfg = config((640, 360), fps, 28, hint).unwrap();
                let expected = match (pattern, discount) {
                    (Pattern::Still | Pattern::Busy, 4) => 0.7,
                    _ => 1.0,
                };
                assert_eq!(
                    cfg.params.get("quant.trellis_key_lambda_scale"),
                    Some(expected)
                );
            }
        }
    }

    #[test]
    fn still_blocks_skip_redundant_motion_trials() {
        let cfg = config(
            (128, 96),
            FrameRate { num: 25, den: 1 },
            28,
            MotionHint::measure(&[100; 128 * 96], &[100; 128 * 96], 128),
        )
        .unwrap();
        assert_eq!(cfg.params.get("refs.second"), Some(0.0));
        assert_eq!(cfg.params.get("decision.final_stage"), Some(0.0));
    }

    #[test]
    fn local_motion_keeps_close_second_reference_candidates() {
        let hint = MotionHint {
            pattern: Pattern::Local,
            discount: 4,
        };
        let fps = FrameRate { num: 25, den: 1 };
        let cfg = config((128, 96), fps, 28, hint).unwrap();
        // A zero margin only refines outright winners at integer precision.
        assert_ne!(cfg.params.get("refs.second_refine_margin"), Some(0.0));
    }

    #[test]
    fn lean_changes_search_but_preserves_reference_capacity() {
        let fps = FrameRate { num: 25, den: 1 };
        for (pattern, second, final_stage, keep_skip) in [
            (Pattern::Still, 0.0, 0.0, 1.0),
            (Pattern::Local, 2.0, 0.0, 1.0),
            (Pattern::Pan, 0.0, 1.0, 0.0),
            (Pattern::Busy, 2.0, 1.0, 0.0),
        ] {
            for discount in [0, 2, 4, 6] {
                let hint = MotionHint { discount, pattern };
                let cfg = config((64, 64), fps, 28, hint).unwrap();
                assert_eq!(cfg.quantizer, 28);
                assert_eq!(cfg.intra_period, 100);
                assert_eq!(cfg.key_qp_offset, Some(discount));
                for (key, expected) in [
                    ("hevc.chroma_qp_offset", 0.0),
                    ("hevc.scaling_list", 0.0),
                    ("structure.unified", 1.0),
                    ("refs.second", second),
                    ("decision.final_stage", final_stage),
                    ("decision.winner_walk_keeps_skip", keep_skip),
                ] {
                    assert_eq!(cfg.params.get(key), Some(expected), "{key} {pattern:?}");
                }
            }
        }
    }
}

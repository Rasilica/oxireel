use super::*;

#[test]
fn all_walks_stay_inside_the_vector_domain() {
    for walk in [0.0, 1.0, 2.0] {
        let params = DecisionParams {
            subpel_walk: walk,
            ..Default::default()
        };
        for x in [i16::MIN, i16::MIN + 1, 0, i16::MAX - 1, i16::MAX] {
            for y in [i16::MIN, i16::MIN + 1, 0, i16::MAX - 1, i16::MAX] {
                let origin = Mv { x, y };
                let check = |mv: Mv| {
                    assert!(mv.x.abs_diff(x) <= 2 && mv.y.abs_diff(y) <= 2);
                    (20., 20.)
                };
                let best = refine_codec_subpel((10., 10., origin), &params, check, PresetQuarter);
                assert_eq!(best.2, origin);
            }
        }
    }
}

#[test]
fn predicted_steps_cannot_wrap_and_win() {
    let predict = QuarterPredict::Model { strength: 0.0 };
    for (i, (dx, dy)) in CROSS.into_iter().enumerate() {
        let edge = |v| match v {
            -1 => i16::MIN,
            1 => i16::MAX,
            _ => 0,
        };
        let best = (
            10.,
            10.,
            Mv {
                x: edge(dx),
                y: edge(dy),
            },
        );
        let mut half = [(40., 40.); 4];
        half[i] = (11., 11.);
        assert_eq!(predicted_vector(best, half, predict), None);
        let mut reject = |_: Mv| panic!("invalid probe");
        for mode in [predict, QuarterPredict::Probe] {
            assert_eq!(predicted_quarter(best, (half, 1.), mode, &mut reject), best);
        }
    }
}

#[test]
fn legal_inward_steps_remain_available() {
    for (edge, direction) in [(i16::MIN, 1), (i16::MAX, -1)] {
        let start = Mv { x: edge, y: edge };
        let target = Mv {
            x: edge + 2 * direction,
            y: edge + direction,
        };
        let cost = |mv: Mv| {
            let d = f32::from(mv.x.abs_diff(target.x)) + f32::from(mv.y.abs_diff(target.y));
            (d, d)
        };
        let winner = refine_subpel(
            (3., 3., start),
            0.,
            (1., 1., 1.),
            (QuarterStage::Always, QuarterPredict::Off),
            cost,
        );
        assert_eq!(winner.2, target);
    }
}

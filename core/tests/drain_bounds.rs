use hopsense_core::{load, score, series::Sample};
use proptest::prelude::*;

proptest! {
    #[test]
    fn sampling_interval_is_never_a_recovery_time(cadence in 0.01f64..10.0, lost in 0usize..2) {
        let mut s = vec![Sample::new(0.0, Some(80.0), true)];
        for i in 1..=lost { s.push(Sample::new(i as f64 * cadence, None, false)); }
        s.push(Sample::new((lost+1) as f64 * cadence, Some(10.0), false));
        let d = score::drain_after_load(&s, Some(10.0));
        prop_assert!(d.unresolved);
        prop_assert_eq!(d.ms, None);
        prop_assert_eq!(d.settled, None);
    }

    #[test]
    fn trailing_losses_never_extend_observed_queueing(extra in 0.01f64..20.0) {
        let mut s = vec![Sample::new(0.0, Some(80.0), true),
            Sample::new(1.0, Some(60.0), false), Sample::new(2.0, Some(40.0), false)];
        let before = score::drain_after_load(&s, Some(10.0));
        s.push(Sample::new(2.0+extra, None, false));
        prop_assert_eq!(before, score::drain_after_load(&s, Some(10.0)));
        prop_assert_eq!(before.ms, Some(1000.0));
        prop_assert_eq!(before.settled, Some(false));
    }

    #[test]
    fn the_selected_upper_bound_and_source_follow_the_measurement(fast in 0.2f64..4.0, slower in 0.2f64..4.0) {
        let burst = |end: f64| {
            let mut s: Vec<_> = (0..20).map(|i| Sample::new(i as f64, Some(10.0), false)).collect();
            s.extend([Sample::new(20.0, Some(80.0), true),
                Sample::new(20.0+end/2.0, Some(60.0), false),
                Sample::new(20.0+end, Some(10.0), false)]);
            s
        };
        let lists = vec![burst(fast+slower), burst(fast)];
        let d = load::bufferbloat(&lists).drain;
        prop_assert_eq!(d.source, Some(1));
        prop_assert_eq!(d.settled, Some(true));
        prop_assert!((d.ms.unwrap()-fast*1000.0).abs() <= 1.001);
        let reversed = load::bufferbloat(&[lists[1].clone(),lists[0].clone()]).drain;
        prop_assert_eq!(reversed.ms, d.ms);
        prop_assert_eq!(reversed.source, Some(0));
    }
}

#[test]
fn losing_every_post_load_probe_does_not_prove_bufferbloat() {
    let s = [
        Sample::new(0.0, Some(80.0), true),
        Sample::new(2.0, None, false),
    ];
    assert_eq!(
        score::drain_after_load(&s, Some(10.0)),
        score::Drain::default()
    );
}

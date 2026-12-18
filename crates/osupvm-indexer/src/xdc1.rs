#[derive(Debug, Clone, Copy)]
pub struct Xdc1Result {
    pub rating: f64,
    #[allow(dead_code)]
    pub rating_rice: f64,
}

extern "C" {
    fn osupvm_xdc1_analyse(
        osu_text: *const std::os::raw::c_char,
        len: usize,
        rate: f64,
        out_rating: *mut f64,
        out_rating_rice: *mut f64,
    ) -> std::os::raw::c_int;
}

/// Run the MIT-licensed XDC1 4K difficulty calculator on raw `.osu` chart text at `rate`.
pub fn analyze_4k(osu_text: &str, rate: f64) -> Option<Xdc1Result> {
    if osu_text.is_empty() || !rate.is_finite() || rate <= 0.1 || rate > 3.0 {
        return None;
    }
    let mut rating = 0.0f64;
    let mut rating_rice = 0.0f64;
    let rc = unsafe {
        osupvm_xdc1_analyse(
            osu_text.as_ptr() as *const std::os::raw::c_char,
            osu_text.len(),
            rate,
            &mut rating,
            &mut rating_rice,
        )
    };
    if rc == 0 && rating.is_finite() && rating_rice.is_finite() && rating_rice > 0.0 {
        Some(Xdc1Result {
            rating,
            rating_rice,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_4k_chart() -> String {
        let mut s = String::from(
            "osu file format v14\n[General]\nMode: 3\n[Metadata]\nTitle:XDC1 Test\nArtist:Demo\nCreator:Test\nVersion:4K\n[Difficulty]\nCircleSize:4\nOverallDifficulty:9\n[TimingPoints]\n0,300,4,1,0,100,1,0\n[HitObjects]\n",
        );
        let patterns: &[&[i32]] = &[&[64, 320], &[192, 448], &[64, 192, 320], &[192, 320, 448]];
        for i in 0..320 {
            let t = 1000 + i * 75;
            for &x in patterns[i as usize % patterns.len()] {
                s.push_str(&format!("{x},192,{t},1,0,0:0:0:0:\n"));
            }
        }
        s
    }

    #[test]
    fn xdc1_evaluates_4k_and_is_strictly_monotonic_with_rate() {
        let chart = sample_4k_chart();
        let r10 = analyze_4k(&chart, 1.0).expect("xdc1 at 1.0x");
        let r12 = analyze_4k(&chart, 1.2).expect("xdc1 at 1.2x");
        let r14 = analyze_4k(&chart, 1.4).expect("xdc1 at 1.4x");
        assert!(
            r10.rating > 50.0 && r10.rating < 95.0,
            "unexpected 1.0x XDC1 points: {}",
            r10.rating
        );
        assert!(r12.rating > r10.rating);
        assert!(r14.rating > r12.rating);
        assert!(r12.rating_rice > r10.rating_rice);
    }
}

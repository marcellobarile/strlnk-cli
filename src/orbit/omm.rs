/// One satellite ready for SGP4 propagation.
#[derive(Debug, Clone)]
pub struct Sat {
    pub norad_id: u32,
    pub name: String,
    pub consts: sgp4::Constants,
    /// Element-set epoch, unix seconds (UTC).
    pub epoch: f64,
}

/// Parses a CelesTrak OMM JSON array leniently: each record is converted
/// on its own and any record that fails is counted as skipped. Returns the
/// parsed satellites and the skipped count; a document that is not a JSON
/// array yields no satellites and zero skipped.
pub fn parse(json: &str) -> (Vec<Sat>, usize) {
    let Ok(records) = serde_json::from_str::<Vec<serde_json::Value>>(json) else {
        return (Vec::new(), 0);
    };
    let total = records.len();
    let sats: Vec<Sat> = records.into_iter().filter_map(sat_from_record).collect();
    let skipped = total - sats.len();
    (sats, skipped)
}

fn sat_from_record(record: serde_json::Value) -> Option<Sat> {
    let elements: sgp4::Elements = serde_json::from_value(record).ok()?;
    let consts = sgp4::Constants::from_elements(&elements).ok()?;
    let norad_id = u32::try_from(elements.norad_id).ok()?;
    let epoch = elements.datetime.and_utc().timestamp_micros() as f64 / 1e6;
    let name = elements.object_name.unwrap_or_else(|| norad_id.to_string());
    Some(Sat {
        norad_id,
        name,
        consts,
        epoch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../../tests/fixtures/orbit/starlink_sample.json");

    fn sample_len() -> usize {
        serde_json::from_str::<Vec<serde_json::Value>>(SAMPLE)
            .unwrap()
            .len()
    }

    #[test]
    fn parse_sample() {
        let (sats, skipped) = parse(SAMPLE);
        assert_eq!(skipped, 0);
        assert_eq!(sats.len(), sample_len());
        assert!(sats.len() >= 200);
        assert!(
            sats.iter().any(|s| s.norad_id >= 100_000),
            "no 6-digit catalog number"
        );
        let s = sats.iter().find(|s| s.norad_id == 58494).unwrap();
        assert_eq!(s.name, "STARLINK-30981");
        assert!(
            (1_796_774_400.0..1_796_947_200.0).contains(&s.epoch),
            "epoch {}",
            s.epoch
        );
    }

    #[test]
    fn parse_skips_bad_record() {
        let mut records: Vec<serde_json::Value> = serde_json::from_str(SAMPLE).unwrap();
        let mut bad = records[0].clone();
        bad["MEAN_MOTION"] = serde_json::Value::from("x");
        records.push(bad);
        let (sats, skipped) = parse(&serde_json::to_string(&records).unwrap());
        assert_eq!(skipped, 1);
        assert_eq!(sats.len(), records.len() - 1);
    }
}

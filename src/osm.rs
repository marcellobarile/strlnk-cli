use std::collections::HashMap;
use std::path::Path;

use crate::geo::{to_local_m, LatLon};
use crate::orbit::fetch::{write_atomic, Http};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WayKind {
    Road,
    Building,
    Rail,
}

/// One OSM way, with points in local metres (east, north) from the site.
#[derive(Debug, Clone, PartialEq)]
pub struct Way {
    pub kind: WayKind,
    pub tier: u8,
    pub name: Option<String>,
    pub pts: Vec<(f64, f64)>,
}

const OSM_API: &str = "https://api.openstreetmap.org/api/0.6/map";
const HALF_LAT_DEG: f64 = 0.0064;
const HALF_LON_DEG: f64 = 0.0085;

/// Ways around `site`, from the on-disk cache for that position, or fetched
/// once from the OSM API and cached. A non-200 response is an error and
/// writes no cache.
pub fn load(cache_dir: &Path, site: LatLon, http: &dyn Http) -> Result<Vec<Way>, String> {
    let path = cache_dir.join(format!("osm_{:.4}_{:.4}.xml", site.lat, site.lon));
    if let Ok(xml) = std::fs::read_to_string(&path) {
        return Ok(parse(&xml, site));
    }
    let url = format!(
        "{OSM_API}?bbox={:.6},{:.6},{:.6},{:.6}",
        site.lon - HALF_LON_DEG,
        site.lat - HALF_LAT_DEG,
        site.lon + HALF_LON_DEG,
        site.lat + HALF_LAT_DEG,
    );
    let (status, xml) = http.get(&url)?;
    if status != 200 {
        return Err(format!("OpenStreetMap: HTTP {status}"));
    }
    if !is_osm_xml(&xml) {
        return Err("OpenStreetMap: response is not OSM XML".into());
    }
    std::fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    write_atomic(&path, &xml)?;
    Ok(parse(&xml, site))
}

fn is_osm_xml(xml: &str) -> bool {
    roxmltree::Document::parse(xml).is_ok_and(|d| d.root_element().has_tag_name("osm"))
}

/// Road, building and rail ways of an OSM XML document, in local metres
/// from `site`. Unresolved node refs are skipped; ways left with fewer than
/// two points are dropped. Malformed XML yields no ways.
pub fn parse(xml: &str, site: LatLon) -> Vec<Way> {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return Vec::new();
    };
    let nodes: HashMap<&str, LatLon> = doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("node"))
        .filter_map(|n| {
            let lat = n.attribute("lat")?.parse().ok()?;
            let lon = n.attribute("lon")?.parse().ok()?;
            Some((n.attribute("id")?, LatLon { lat, lon }))
        })
        .collect();
    doc.root_element()
        .children()
        .filter(|n| n.has_tag_name("way"))
        .filter_map(|w| way(w, &nodes, site))
        .collect()
}

fn way(w: roxmltree::Node, nodes: &HashMap<&str, LatLon>, site: LatLon) -> Option<Way> {
    let tags: HashMap<&str, &str> = w
        .children()
        .filter(|c| c.has_tag_name("tag"))
        .filter_map(|c| Some((c.attribute("k")?, c.attribute("v")?)))
        .collect();
    let (kind, value) = if let Some(v) = tags.get("building") {
        (WayKind::Building, *v)
    } else if let Some(v) = tags.get("railway") {
        (WayKind::Rail, *v)
    } else {
        (WayKind::Road, *tags.get("highway")?)
    };
    let pts: Vec<(f64, f64)> = w
        .children()
        .filter(|c| c.has_tag_name("nd"))
        .filter_map(|c| nodes.get(c.attribute("ref")?))
        .map(|&p| to_local_m(site, p))
        .collect();
    (pts.len() >= 2).then(|| Way {
        kind,
        tier: tier(kind, value),
        name: tags.get("name").map(|n| n.to_string()),
        pts,
    })
}

/// Drawing weight, as in the look-and-feel spike: major roads 3, minor
/// roads 2, service roads and rail 1, buildings and paths 0.
fn tier(kind: WayKind, value: &str) -> u8 {
    match (kind, value) {
        (WayKind::Building, _) => 0,
        (WayKind::Rail, _) => 1,
        (_, "motorway" | "trunk" | "primary" | "secondary") => 3,
        (_, "tertiary" | "unclassified" | "residential") => 2,
        (_, "service" | "track" | "living_street") => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orbit::fetch::fake::FakeHttp;

    const SAMPLE: &str = include_str!("../tests/fixtures/osm/sample.osm");
    const SITE: LatLon = LatLon {
        lat: 25.997,
        lon: -97.156,
    };

    #[test]
    fn osm_cache_hit_no_fetch() {
        let dir = tempfile::tempdir().unwrap();
        let http = FakeHttp::new(Ok((200, SAMPLE.to_string())));
        let first = load(dir.path(), SITE, &http).unwrap();
        assert_eq!(http.calls(), 1);
        assert_eq!(
            http.urls.borrow()[0],
            "https://api.openstreetmap.org/api/0.6/map?bbox=-97.164500,25.990600,-97.147500,26.003400"
        );
        assert!(dir.path().join("osm_25.9970_-97.1560.xml").exists());

        let again = FakeHttp::new(Err("must not be called".into()));
        assert_eq!(load(dir.path(), SITE, &again).unwrap(), first);
        assert_eq!(again.calls(), 0);
    }

    #[test]
    fn osm_fetch_error_writes_no_cache() {
        let dir = tempfile::tempdir().unwrap();
        let http = FakeHttp::new(Ok((509, "Bandwidth limit exceeded".into())));
        assert!(load(dir.path(), SITE, &http).is_err());
        assert!(!dir.path().join("osm_25.9970_-97.1560.xml").exists());
    }

    #[test]
    fn osm_non_osm_body_writes_no_cache() {
        let dir = tempfile::tempdir().unwrap();
        for body in ["<html><body>Down for maintenance</body></html>", "not xml"] {
            let http = FakeHttp::new(Ok((200, body.into())));
            assert!(load(dir.path(), SITE, &http).is_err(), "accepted {body:?}");
        }
        assert!(!dir.path().join("osm_25.9970_-97.1560.xml").exists());
    }

    #[test]
    fn osm_parse_sample() {
        let ways = parse(SAMPLE, SITE);
        let roads = ways.iter().filter(|w| w.kind == WayKind::Road).count();
        let buildings: Vec<_> = ways
            .iter()
            .filter(|w| w.kind == WayKind::Building)
            .collect();
        assert!(roads > 0, "no roads");
        assert!(!buildings.is_empty(), "no buildings");
        assert!(buildings.iter().all(|w| w.tier == 0));
        assert!(ways.iter().all(|w| w.pts.len() >= 2));

        let main_road: Vec<_> = ways
            .iter()
            .filter(|w| w.name.as_deref() == Some("Boca Chica Boulevard"))
            .collect();
        assert!(!main_road.is_empty(), "named road missing");
        assert!(main_road
            .iter()
            .all(|w| w.kind == WayKind::Road && w.tier == 2));

        let near = ways
            .iter()
            .flat_map(|w| &w.pts)
            .all(|&(e, n)| e.abs() < 2000.0 && n.abs() < 2000.0);
        assert!(near, "points not in local metres around the site");
    }

    #[test]
    fn tiers_follow_highway_class() {
        assert_eq!(tier(WayKind::Building, "yes"), 0);
        assert_eq!(tier(WayKind::Rail, "rail"), 1);
        assert_eq!(tier(WayKind::Road, "primary"), 3);
        assert_eq!(tier(WayKind::Road, "residential"), 2);
        assert_eq!(tier(WayKind::Road, "track"), 1);
        assert_eq!(tier(WayKind::Road, "footway"), 0);
    }
}

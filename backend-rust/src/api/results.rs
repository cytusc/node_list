//! `/api/results` query semantics: filter, sort, paginate, facets, summary.
//!
//! Mirrors `webman/app/service/LiveResults.php` (itself aligned with the Go API).
//! Summary and facets always describe the *whole* available set; only `total`
//! and `nodes` are affected by the request filters.

use std::cmp::Ordering;
use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::country;
use super::ipclass;
use super::presenter::{self, Obj, num_value};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortKey {
    Country,
    Name,
    Type,
    Source,
    Speed,
    AsnOrganization,
    IPSource,
    IPAttributes,
    IPPure,
    TrafficRatio,
}

impl SortKey {
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "country" => SortKey::Country,
            "name" => SortKey::Name,
            "type" => SortKey::Type,
            "source" => SortKey::Source,
            "speed" => SortKey::Speed,
            "asnOrganization" => SortKey::AsnOrganization,
            "ipSource" => SortKey::IPSource,
            "ipAttributes" => SortKey::IPAttributes,
            "ippure" => SortKey::IPPure,
            "trafficRatio" => SortKey::TrafficRatio,
            _ => return None,
        })
    }

    fn is_numeric(self) -> bool {
        matches!(
            self,
            SortKey::Speed | SortKey::IPPure | SortKey::TrafficRatio
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Asc,
    Desc,
}

impl Direction {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "" | "desc" => Some(Direction::Desc),
            "asc" => Some(Direction::Asc),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Feature {
    Tls,
    Reality,
    Udp,
}

impl Feature {
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "tls" => Feature::Tls,
            "reality" => Feature::Reality,
            "udp" => Feature::Udp,
            _ => return None,
        })
    }
    fn label(self) -> &'static str {
        match self {
            Feature::Tls => "TLS",
            Feature::Reality => "Reality",
            Feature::Udp => "UDP",
        }
    }
    fn value(self) -> &'static str {
        match self {
            Feature::Tls => "tls",
            Feature::Reality => "reality",
            Feature::Udp => "udp",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ResultsQuery {
    pub page: i64,
    pub limit: i64,
    pub search: String,
    pub countries: Vec<String>,
    pub types: Vec<String>,
    pub networks: Vec<String>,
    pub sources: Vec<String>,
    pub features: Vec<Feature>,
    pub ip_sources: Vec<String>,
    pub ip_attributes: Vec<String>,
    pub media: Vec<String>,
    pub min_speed: f64,
    pub sort: Option<SortKey>,
    pub preferred: bool,
    pub direction: Direction,
}

#[derive(Clone, Debug)]
pub struct Limits {
    pub default_limit: i64,
    pub max_limit: i64,
    pub voting_version: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            default_limit: 50,
            max_limit: 200,
            voting_version: 8,
        }
    }
}

pub const INVALID_MESSAGE: &str = "节点分页、筛选或排序参数无效。";

fn raw<'a>(params: &'a HashMap<String, String>, key: &str) -> Option<&'a String> {
    params.get(key)
}

fn split_list(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(',')
        .filter(|part| !part.is_empty())
        .map(|part| part.to_string())
        .collect()
}

fn positive_int(raw: Option<&String>, fallback: i64) -> Result<i64, ()> {
    let Some(raw) = raw else {
        return Ok(fallback);
    };
    if raw.is_empty() {
        return Ok(fallback);
    }
    let bytes = raw.as_bytes();
    let digits_start = usize::from(matches!(bytes.first(), Some(b'+') | Some(b'-')));
    if digits_start == bytes.len()
        || !bytes[digits_start..].iter().all(u8::is_ascii_digit)
        || bytes[digits_start..].is_empty()
    {
        return Err(());
    }
    let value: i64 = raw.parse().map_err(|_| ())?;
    if value < 1 {
        return Err(());
    }
    Ok(value)
}

fn min_speed(raw: Option<&String>) -> Result<f64, ()> {
    let Some(raw) = raw else {
        return Ok(0.0);
    };
    if raw.is_empty() {
        return Ok(0.0);
    }
    let value: f64 = raw.trim().parse().map_err(|_| ())?;
    if !value.is_finite() || value < 0.0 {
        return Err(());
    }
    Ok(value)
}

pub fn parse_query(
    params: &HashMap<String, String>,
    limits: &Limits,
) -> Result<Option<ResultsQuery>, ()> {
    if !params.contains_key("page") && !params.contains_key("limit") {
        return Ok(None);
    }
    let page = positive_int(raw(params, "page"), 1)?;
    let limit = positive_int(raw(params, "limit"), limits.default_limit)?;
    if limit > limits.max_limit {
        return Err(());
    }

    let sort_raw = raw(params, "sort").map(String::as_str).unwrap_or("");
    let preferred = sort_raw == "preferred";
    let sort = SortKey::parse(sort_raw);
    if !sort_raw.is_empty() && !preferred && sort.is_none() {
        return Err(());
    }

    let direction =
        Direction::parse(raw(params, "direction").map(String::as_str).unwrap_or("")).ok_or(())?;

    let min_speed = min_speed(raw(params, "minSpeed"))?;

    let mut features = Vec::new();
    for value in split_list(raw(params, "features").map(String::as_str).unwrap_or("")) {
        features.push(Feature::parse(&value).ok_or(())?);
    }

    Ok(Some(ResultsQuery {
        page,
        limit,
        search: raw(params, "q")
            .map(|value| value.trim().to_lowercase())
            .unwrap_or_default(),
        countries: split_list(raw(params, "country").map(String::as_str).unwrap_or("")),
        types: split_list(raw(params, "type").map(String::as_str).unwrap_or("")),
        networks: split_list(raw(params, "network").map(String::as_str).unwrap_or("")),
        sources: split_list(raw(params, "source").map(String::as_str).unwrap_or("")),
        features,
        ip_sources: split_list(raw(params, "ipSource").map(String::as_str).unwrap_or("")),
        ip_attributes: split_list(
            raw(params, "ipAttributes")
                .map(String::as_str)
                .unwrap_or(""),
        ),
        media: split_list(raw(params, "media").map(String::as_str).unwrap_or("")),
        min_speed,
        sort,
        preferred,
        direction,
    }))
}

#[derive(Clone, Debug, Default)]
pub struct Row {
    pub identity: String,
    pub has_original_link: bool,
    pub country: String,
    pub region: String,
    pub name: String,
    pub base_name: String,
    pub server: String,
    pub sni: String,
    pub node_type: String,
    pub protocol: String,
    pub network: String,
    pub source: String,
    pub speed: f64,
    pub tls: bool,
    pub reality: bool,
    pub udp: bool,
    pub speed_test: bool,
    pub media_check: bool,
    pub attributes_ip: String,
    pub ip_status: String,
    pub ip_source: String,
    pub asn_organization: String,
    pub ip_score: Option<f64>,
    pub human_percent: Option<f64>,
    pub classification: Value,
    pub ip_attributes: Vec<String>,
    pub reachable: bool,
    pub connectivity_error: String,
    pub connectivity_at: String,
    pub reported_exit_ip: String,
    pub exit_error: String,
    pub exit_at: String,
    pub media: Vec<String>,
}

impl Row {
    pub fn region_or_unknown(country: &str) -> String {
        if country.is_empty() {
            "unknown".into()
        } else {
            country.to_string()
        }
    }

    fn has_classification(&self) -> bool {
        self.classification.is_object()
    }

    fn feature(&self, feature: Feature) -> bool {
        match feature {
            Feature::Tls => self.tls,
            Feature::Reality => self.reality,
            Feature::Udp => self.udp,
        }
    }
}

fn contains(haystack: &[String], needle: &str) -> bool {
    haystack.iter().any(|item| item == needle)
}

fn match_row(row: &Row, q: &ResultsQuery, speed_test: bool, media_check: bool) -> bool {
    if !q.countries.is_empty() && !contains(&q.countries, &row.region) {
        return false;
    }
    if !q.types.is_empty() && !contains(&q.types, &row.protocol) {
        return false;
    }
    if !q.networks.is_empty() && !contains(&q.networks, &row.network) {
        return false;
    }
    if !q.sources.is_empty() && !contains(&q.sources, &row.source) {
        return false;
    }
    for feature in &q.features {
        if !row.feature(*feature) {
            return false;
        }
    }
    if !q.search.is_empty() {
        let needle = &q.search;
        let fields = [
            &row.name,
            &row.base_name,
            &row.server,
            &row.sni,
            &row.country,
        ];
        if !fields
            .iter()
            .any(|field| field.to_lowercase().contains(needle))
        {
            let codes = country::codes_matching(needle);
            if !contains(&codes, &row.region) {
                return false;
            }
        }
    }
    if !q.ip_sources.is_empty() {
        if row.ip_status != "success" {
            return false;
        }
        if !contains(&q.ip_sources, &row.ip_source) {
            return false;
        }
    }
    if !q.ip_attributes.is_empty() {
        if row.ip_status != "success" && !row.has_classification() {
            return false;
        }
        if !row
            .ip_attributes
            .iter()
            .any(|item| contains(&q.ip_attributes, item))
        {
            return false;
        }
    }
    if q.min_speed > 0.0 && speed_test && row.speed < q.min_speed * 1024.0 {
        return false;
    }
    if !q.media.is_empty() && media_check {
        if q.media.iter().any(|item| !contains(&row.media, item)) {
            return false;
        }
    }
    true
}

#[derive(Clone, Debug)]
enum SortVal {
    Null,
    Num(f64),
    Text(String),
}

fn cmp_values(a: &SortVal, b: &SortVal, dir: Direction, natural: bool) -> Ordering {
    let (a_null, b_null) = (matches!(a, SortVal::Null), matches!(b, SortVal::Null));
    if a_null && b_null {
        return Ordering::Equal;
    }
    if a_null {
        return Ordering::Greater; // NULLS LAST, regardless of direction
    }
    if b_null {
        return Ordering::Less;
    }
    let mut ord = match (a, b) {
        (SortVal::Num(a), SortVal::Num(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
        (SortVal::Text(a), SortVal::Text(b)) if natural => natural_cmp(a, b),
        (SortVal::Text(a), SortVal::Text(b)) => a.cmp(b),
        // Defensive: key kinds are homogeneous per column.
        _ => Ordering::Equal,
    };
    if dir == Direction::Desc {
        ord = ord.reverse();
    }
    ord
}

/// PHP `strnatcmp`: digit runs compare numerically, everything else bytewise.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    // UTF-8 preserves scalar ordering. ASCII digits always start on a valid boundary.
    let (left, right) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if left[i].is_ascii_digit() && right[j].is_ascii_digit() {
            let mut ie = i;
            while ie < a.len() && left[ie].is_ascii_digit() {
                ie += 1;
            }
            let mut je = j;
            while je < b.len() && right[je].is_ascii_digit() {
                je += 1;
            }
            let ta = a[i..ie].trim_start_matches('0');
            let tb = b[j..je].trim_start_matches('0');
            let ord = match ta.len().cmp(&tb.len()) {
                Ordering::Equal => ta.cmp(tb),
                other => other,
            };
            if ord != Ordering::Equal {
                return ord;
            }
            i = ie;
            j = je;
            continue;
        }
        let ord = left[i].cmp(&right[j]);
        if ord != Ordering::Equal {
            return ord;
        }
        i += 1;
        j += 1;
    }
    // Keep the original character-count tie break, including leading zeros.
    a.chars().count().cmp(&b.chars().count())
}

fn strip_emoji(text: &str) -> String {
    text.chars()
        .filter(|c| !('\u{1F1E6}'..='\u{1F1FF}').contains(c))
        .collect()
}

fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    if raw.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in ["%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(dt) = DateTime::parse_from_str(raw, fmt) {
            return Some(dt.with_timezone(&Utc));
        }
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(raw, fmt) {
            return Some(dt.and_utc());
        }
    }
    None
}

fn within(raw: &str, now: DateTime<Utc>, back: Duration, fwd: Duration) -> bool {
    match parse_time(raw) {
        None => false,
        Some(dt) => dt >= now - back && dt <= now + fwd,
    }
}

fn evidence_object(value: &Value) -> Obj {
    match value {
        Value::Object(map) => map.clone(),
        _ => Obj::new(),
    }
}

pub fn is_preferred(row: &Row, now: DateTime<Utc>, voting_version: i64) -> bool {
    if !row.reachable || !row.connectivity_error.is_empty() || !row.exit_error.is_empty() {
        return false;
    }
    if row.reported_exit_ip.is_empty() {
        return false;
    }
    if !within(
        &row.connectivity_at,
        now,
        Duration::minutes(45),
        Duration::minutes(1),
    ) {
        return false;
    }
    if !within(
        &row.exit_at,
        now,
        Duration::minutes(45),
        Duration::minutes(1),
    ) {
        return false;
    }
    let Value::Object(classification) = &row.classification else {
        return false;
    };
    if classification.get("state").and_then(Value::as_str) != Some("residential") {
        return false;
    }
    let version = classification
        .get("version")
        .map(presenter::php_string)
        .unwrap_or_default();
    if version != voting_version.to_string() {
        return false;
    }
    if row.attributes_ip != row.reported_exit_ip {
        return false;
    }
    if classification
        .get("ip")
        .map(presenter::php_string)
        .unwrap_or_default()
        != row.reported_exit_ip
    {
        return false;
    }
    if !within(
        classification
            .get("checkedAt")
            .map(presenter::php_string)
            .unwrap_or_default()
            .as_str(),
        now,
        Duration::hours(24),
        Duration::minutes(1),
    ) {
        return false;
    }
    let Some(evidence) = classification.get("evidence").and_then(Value::as_array) else {
        return false;
    };
    for item in evidence {
        let ev = evidence_object(item);
        let checked = ev
            .get("checkedAt")
            .map(presenter::php_string)
            .unwrap_or_default();
        if !within(&checked, now, Duration::hours(24), Duration::minutes(1)) {
            return false;
        }
    }
    true
}

fn sort_value(row: &Row, key: SortKey, _now: DateTime<Utc>, _voting_version: i64) -> SortVal {
    match key {
        SortKey::Speed => SortVal::Num(row.speed),
        SortKey::Name => {
            let source = if !row.base_name.is_empty() {
                &row.base_name
            } else {
                &row.name
            };
            SortVal::Text(strip_emoji(source))
        }
        SortKey::Country => text_or_null(&row.country),
        SortKey::Type => text_or_null(&row.node_type),
        SortKey::Source => text_or_null(&row.source),
        SortKey::AsnOrganization => {
            if row.ip_status != "success" {
                SortVal::Null
            } else {
                text_or_null(&row.asn_organization)
            }
        }
        SortKey::IPSource => {
            if row.ip_status != "success" {
                SortVal::Null
            } else {
                text_or_null(&row.ip_source)
            }
        }
        SortKey::IPAttributes => {
            if row.ip_status == "success" || row.has_classification() {
                text_or_null(&row.ip_attributes.join(" · "))
            } else {
                SortVal::Null
            }
        }
        SortKey::IPPure => {
            if row.ip_status == "success" {
                SortVal::Num(row.ip_score.unwrap_or(0.0))
            } else {
                SortVal::Null
            }
        }
        SortKey::TrafficRatio => {
            if row.ip_status == "success" {
                match row.human_percent {
                    Some(value) => SortVal::Num(value),
                    None => SortVal::Null,
                }
            } else {
                SortVal::Null
            }
        }
    }
}

fn text_or_null(value: &str) -> SortVal {
    if value.is_empty() {
        SortVal::Null
    } else {
        SortVal::Text(value.to_string())
    }
}

#[derive(Clone, Copy)]
enum SortDim {
    Preferred,
    Identity,
    Col(SortKey, Direction, bool),
}

fn sort_dims(q: Option<&ResultsQuery>, speed_test: bool) -> Vec<SortDim> {
    let mut dims = Vec::new();
    match q {
        None => {
            dims.push(SortDim::Preferred);
            if speed_test {
                dims.push(SortDim::Col(SortKey::Speed, Direction::Desc, false));
            } else {
                dims.push(SortDim::Col(SortKey::Name, Direction::Asc, true));
            }
        }
        Some(q) if q.preferred || q.sort.is_none() => {
            dims.push(SortDim::Preferred);
            if speed_test {
                dims.push(SortDim::Col(SortKey::Speed, Direction::Desc, false));
            } else {
                dims.push(SortDim::Col(SortKey::Name, Direction::Asc, true));
            }
        }
        Some(q) => {
            let key = q.sort.unwrap_or(SortKey::Name);
            if key == SortKey::Speed {
                if speed_test {
                    dims.push(SortDim::Col(SortKey::Speed, q.direction, false));
                } else {
                    dims.push(SortDim::Col(SortKey::Name, Direction::Asc, true));
                }
            } else {
                dims.push(SortDim::Col(key, q.direction, !key.is_numeric()));
            }
        }
    }
    // Identity is always the final tie-breaker so pagination is stable.
    dims.push(SortDim::Identity);
    dims
}

fn sort_rows<'a>(
    rows: impl Iterator<Item = &'a Row>,
    q: Option<&ResultsQuery>,
    speed_test: bool,
    now: DateTime<Utc>,
    voting_version: i64,
) -> Vec<&'a Row> {
    let dims = sort_dims(q, speed_test);
    let mut decorated: Vec<(&Row, Vec<SortVal>)> = rows
        .map(|row| {
            let mut vals = Vec::with_capacity(dims.len());
            for dim in &dims {
                vals.push(match dim {
                    SortDim::Preferred => SortVal::Num(if is_preferred(row, now, voting_version) {
                        1.0
                    } else {
                        0.0
                    }),
                    SortDim::Identity => SortVal::Text(row.identity.clone()),
                    SortDim::Col(key, _, _) => sort_value(row, *key, now, voting_version),
                });
            }
            (row, vals)
        })
        .collect();

    decorated.sort_by(|a, b| {
        for (idx, dim) in dims.iter().enumerate() {
            let (dir, natural) = match dim {
                SortDim::Preferred => (Direction::Desc, false),
                SortDim::Identity => (Direction::Asc, true),
                SortDim::Col(_, dir, natural) => (*dir, *natural),
            };
            let ord = cmp_values(&a.1[idx], &b.1[idx], dir, natural);
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    });
    decorated.into_iter().map(|(row, _)| row).collect()
}

pub fn resolve_page<'a>(
    facts: &'a Facts,
    q: Option<&ResultsQuery>,
    now: DateTime<Utc>,
    voting_version: i64,
) -> (Vec<&'a Row>, usize, i64, i64) {
    let filtered = facts
        .rows
        .iter()
        .filter(|row| q.is_none_or(|q| match_row(row, q, facts.speed_test, facts.media_check)));
    let ordered = sort_rows(filtered, q, facts.speed_test, now, voting_version);
    let total = ordered.len();
    let Some(q) = q else {
        return (ordered, total, 0, 0);
    };
    let limit = q.limit.max(1);
    let pages = (total.div_ceil(limit as usize) as i64).max(1);
    let page = q.page.clamp(1, pages);
    let offset = ((page - 1) * limit) as usize;
    let rows = ordered
        .into_iter()
        .skip(offset)
        .take(limit as usize)
        .collect();
    (rows, total, page, limit)
}

#[derive(Default)]
pub struct Facets {
    pub country: Vec<(String, String, usize)>,
    pub r#type: Vec<(String, String, usize)>,
    pub network: Vec<(String, String, usize)>,
    pub source: Vec<(String, String, usize)>,
    pub ip_source: Vec<(String, String, usize)>,
    pub ip_attributes: Vec<(String, String, usize)>,
    pub media: Vec<(String, String, usize)>,
    pub features: Vec<(String, String, usize)>,
}

fn add(map: &mut HashMap<String, usize>, key: String) {
    *map.entry(key).or_insert(0) += 1;
}

fn bucket(
    map: &HashMap<String, usize>,
    label: impl Fn(&str) -> String,
) -> Vec<(String, String, usize)> {
    let mut items: Vec<(String, String, usize)> = map
        .iter()
        .map(|(value, count)| (value.clone(), label(value), *count))
        .collect();
    items.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| natural_cmp(&a.0, &b.0)));
    items
}

pub fn compute_facets(rows: &[Row]) -> Facets {
    let mut countries = HashMap::new();
    let mut types = HashMap::new();
    let mut networks = HashMap::new();
    let mut source = HashMap::new();
    let mut ip_sources = HashMap::new();
    let mut attributes = HashMap::new();
    let mut media = HashMap::new();
    let mut features = HashMap::new();

    for row in rows {
        if !row.region.is_empty() {
            add(&mut countries, row.region.clone());
        }
        if !row.protocol.is_empty() {
            add(&mut types, row.protocol.clone());
        }
        if !row.network.is_empty() {
            add(&mut networks, row.network.clone());
        }
        if !row.source.is_empty() {
            add(&mut source, row.source.clone());
        }
        if row.ip_status == "success" && !row.ip_source.is_empty() {
            add(&mut ip_sources, row.ip_source.clone());
        }
        if row.tls {
            add(&mut features, "tls".into());
        }
        if row.reality {
            add(&mut features, "reality".into());
        }
        if row.udp {
            add(&mut features, "udp".into());
        }
        if row.ip_status == "success" || row.has_classification() {
            for value in &row.ip_attributes {
                if !value.is_empty() {
                    add(&mut attributes, value.clone());
                }
            }
        }
        for value in &row.media {
            if !value.is_empty() {
                add(&mut media, value.clone());
            }
        }
    }

    let mut facets = Facets {
        country: bucket(&countries, |v| country::name(v)),
        r#type: bucket(&types, |v| v.to_uppercase()),
        network: bucket(&networks, |v| v.to_uppercase()),
        source: bucket(&source, |v| v.to_string()),
        ip_source: bucket(&ip_sources, |v| v.to_string()),
        ip_attributes: bucket(&attributes, |v| v.to_string()),
        media: bucket(&media, |v| v.to_string()),
        features: Vec::new(),
    };
    facets.features = [Feature::Tls, Feature::Reality, Feature::Udp]
        .into_iter()
        .map(|feature| {
            let count = features.get(feature.value()).copied().unwrap_or(0);
            (
                feature.value().to_string(),
                feature.label().to_string(),
                count,
            )
        })
        .collect();
    facets
}

fn facet_json(items: &[(String, String, usize)]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|(value, label, count)| json!({"value": value, "label": label, "count": count}))
            .collect(),
    )
}

impl Facets {
    pub fn to_json(&self) -> Value {
        json!({
            "country": facet_json(&self.country),
            "type": facet_json(&self.r#type),
            "network": facet_json(&self.network),
            "source": facet_json(&self.source),
            "ipSource": facet_json(&self.ip_source),
            "ipAttributes": facet_json(&self.ip_attributes),
            "features": facet_json(&self.features),
            "media": facet_json(&self.media),
        })
    }
}

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    let n = values.len();
    let rank = 0.5 * (n as f64 - 1.0);
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    if lo == hi {
        values[lo]
    } else {
        values[lo] + (rank - lo as f64) * (values[hi] - values[lo])
    }
}

pub struct Facts {
    rows: Vec<Row>,
    speed_test: bool,
    media_check: bool,
    summary: Value,
    facets: Value,
}

impl Facts {
    pub fn new(rows: Vec<Row>) -> Self {
        let mut country_set: HashMap<&str, ()> = HashMap::new();
        let mut max_speed = 0.0f64;
        let mut speeds = Vec::new();
        let mut speed_test = false;
        let mut media_check = false;
        for row in &rows {
            if !row.country.is_empty() {
                country_set.insert(row.country.as_str(), ());
            }
            if row.speed > 0.0 {
                max_speed = max_speed.max(row.speed);
                speeds.push(row.speed);
            }
            speed_test |= row.speed_test;
            media_check |= row.media_check;
        }
        Self {
            speed_test,
            media_check,
            summary: json!({
                "countries": country_set.len(),
                "maxSpeed": num_value(max_speed),
                "median": num_value(median(&mut speeds)),
            }),
            facets: compute_facets(&rows).to_json(),
            rows,
        }
    }
}

pub fn build_body(
    facts: &Facts,
    page_rows: &[&Row],
    payloads: &HashMap<String, Value>,
    total: usize,
    page: i64,
    limit: i64,
) -> Option<Value> {
    let mut nodes = Vec::with_capacity(page_rows.len());
    for row in page_rows {
        let payload = payloads.get(&row.identity)?;
        let mut node = presenter::render_node(payload);
        if let Value::Object(map) = &mut node {
            map.insert("identity".into(), Value::String(row.identity.clone()));
            map.insert("hasOriginalLink".into(), Value::Bool(row.has_original_link));
        }
        nodes.push(node);
    }

    Some(json!({
        "speedTest": facts.speed_test,
        "mediaCheck": facts.media_check,
        "totalNodes": facts.rows.len(),
        "summary": facts.summary,
        "facets": facts.facets,
        "nodes": nodes,
        "total": total,
        "page": page,
        "limit": limit,
    }))
}

/// Normalises a `node_explorer_live_facts` row where the scalar columns were
/// read as text, which is how PDO returns them and how the Go API scanned them.
pub struct FactColumns {
    pub identity: String,
    pub country: String,
    pub ip_status: String,
    pub has_original_link: Option<String>,
    pub region: Option<String>,
    pub name: Option<String>,
    pub base_name: Option<String>,
    pub server: Option<String>,
    pub sni: Option<String>,
    pub node_type: Option<String>,
    pub protocol: Option<String>,
    pub network: Option<String>,
    pub source: Option<String>,
    pub speed: Option<String>,
    pub tls: Option<String>,
    pub reality: Option<String>,
    pub udp: Option<String>,
    pub speed_test: Option<String>,
    pub media_check: Option<String>,
    pub attributes_ip: Option<String>,
    pub ip_source: Option<String>,
    pub asn_organization: Option<String>,
    pub ip_score: Option<String>,
    pub human_percent: Option<String>,
    pub classification: Value,
    pub ip_attributes: Value,
    pub reachable: Option<String>,
    pub connectivity_error: Option<String>,
    pub connectivity_at: Option<String>,
    pub reported_exit_ip: Option<String>,
    pub exit_error: Option<String>,
    pub exit_at: Option<String>,
    pub media: Value,
}

fn text_bool(raw: Option<&String>) -> bool {
    match raw {
        None => false,
        Some(value) => !value.is_empty() && value != "f" && value != "false" && value != "0",
    }
}

fn text_opt(raw: Option<&String>) -> Option<f64> {
    raw.filter(|value| !value.is_empty())
        .and_then(|value| value.parse::<f64>().ok())
}

pub fn row_from_columns(f: FactColumns) -> Row {
    let classification = match &f.classification {
        Value::Null => Value::Null,
        Value::Object(_) => f.classification.clone(),
        Value::String(raw) => serde_json::from_str(raw).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let ip_attributes_raw: Vec<Value> = match &f.ip_attributes {
        Value::Array(items) => items.clone(),
        Value::String(raw) => serde_json::from_str(raw).unwrap_or_default(),
        _ => Vec::new(),
    };
    let synthetic = ipclass::synthetic(
        f.attributes_ip.as_deref().unwrap_or(""),
        Some(&classification),
        &ip_attributes_raw,
    );
    let normalized = ipclass::normalize(&synthetic);
    let classification = normalized
        .get("classification")
        .cloned()
        .unwrap_or(Value::Null);
    let ip_attributes: Vec<String> = normalized
        .get("attributes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(presenter::scalar_string)
                .filter(|value| !value.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let media: Vec<String> = match &f.media {
        Value::Array(items) => items
            .iter()
            .map(presenter::scalar_string)
            .filter(|value| !value.is_empty())
            .collect(),
        Value::String(raw) => serde_json::from_str::<Vec<Value>>(raw)
            .unwrap_or_default()
            .iter()
            .map(presenter::scalar_string)
            .filter(|value| !value.is_empty())
            .collect(),
        _ => Vec::new(),
    };

    let country = f.country;
    Row {
        identity: f.identity,
        has_original_link: text_bool(f.has_original_link.as_ref()),
        region: f
            .region
            .clone()
            .unwrap_or_else(|| Row::region_or_unknown(&country)),
        name: f.name.unwrap_or_default(),
        base_name: f.base_name.unwrap_or_default(),
        server: f.server.unwrap_or_default(),
        sni: f.sni.unwrap_or_default(),
        node_type: f.node_type.unwrap_or_default(),
        protocol: f
            .protocol
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "unknown".into()),
        network: f
            .network
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "unknown".into()),
        source: f
            .source
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "unknown".into()),
        speed: text_opt(f.speed.as_ref()).unwrap_or(0.0),
        tls: text_bool(f.tls.as_ref()),
        reality: text_bool(f.reality.as_ref()),
        udp: text_bool(f.udp.as_ref()),
        speed_test: text_bool(f.speed_test.as_ref()),
        media_check: text_bool(f.media_check.as_ref()),
        attributes_ip: f.attributes_ip.unwrap_or_default(),
        ip_status: f.ip_status,
        ip_source: f.ip_source.unwrap_or_default(),
        asn_organization: f.asn_organization.unwrap_or_default(),
        ip_score: text_opt(f.ip_score.as_ref()),
        human_percent: text_opt(f.human_percent.as_ref()),
        classification,
        ip_attributes,
        reachable: text_bool(f.reachable.as_ref()),
        connectivity_error: f.connectivity_error.unwrap_or_default(),
        connectivity_at: f.connectivity_at.unwrap_or_default(),
        reported_exit_ip: f.reported_exit_ip.unwrap_or_default(),
        exit_error: f.exit_error.unwrap_or_default(),
        exit_at: f.exit_at.unwrap_or_default(),
        media,
        country,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(identity: &str, name: &str, speed: f64) -> Row {
        Row {
            identity: identity.into(),
            name: name.into(),
            region: "US".into(),
            country: "US".into(),
            protocol: "vless".into(),
            network: "tcp".into(),
            speed,
            ..Default::default()
        }
    }

    #[test]
    fn natural_sort_orders_numbers() {
        assert_eq!(natural_cmp("node2", "node10"), Ordering::Less);
        assert_eq!(natural_cmp("香港2号", "香港10号"), Ordering::Less);
        assert_eq!(natural_cmp("🇺🇸01", "🇺🇸1"), Ordering::Greater);
        assert_eq!(natural_cmp("001", "1港"), Ordering::Greater);
        assert_eq!(natural_cmp("0a", "00b"), Ordering::Less);
        assert_eq!(
            natural_cmp("100000000000000000000", "99"),
            Ordering::Greater
        );
        assert_eq!(natural_cmp("🇺🇸 A", "🇺🇸 A"), Ordering::Equal);
        assert_eq!(natural_cmp("a2b", "a10b"), Ordering::Less);
    }

    #[test]
    fn pagination_clamps_to_last_page() {
        let rows: Vec<Row> = (0..25)
            .map(|i| {
                let mut row = row(&format!("n{i:02}"), &format!("n{i}"), i as f64);
                row.speed_test = true;
                row
            })
            .collect();
        let q = ResultsQuery {
            page: 99,
            limit: 10,
            search: String::new(),
            countries: vec![],
            types: vec![],
            networks: vec![],
            sources: vec![],
            features: vec![],
            ip_sources: vec![],
            ip_attributes: vec![],
            media: vec![],
            min_speed: 0.0,
            sort: Some(SortKey::Speed),
            preferred: false,
            direction: Direction::Desc,
        };
        let facts = Facts::new(rows);
        let (page_rows, total, page, limit) = resolve_page(&facts, Some(&q), Utc::now(), 8);
        assert_eq!(total, 25);
        assert_eq!(page, 3);
        assert_eq!(limit, 10);
        assert_eq!(page_rows.len(), 5);
        assert_eq!(page_rows[0].identity, "n04");
    }

    #[test]
    fn search_falls_back_to_country_names() {
        let mut row = row("n1", "alpha", 1.0);
        row.country = "HK".into();
        row.region = "HK".into();
        let q = ResultsQuery {
            page: 1,
            limit: 10,
            search: "香港".into(),
            countries: vec![],
            types: vec![],
            networks: vec![],
            sources: vec![],
            features: vec![],
            ip_sources: vec![],
            ip_attributes: vec![],
            media: vec![],
            min_speed: 0.0,
            sort: None,
            preferred: false,
            direction: Direction::Desc,
        };
        let facts = Facts::new(vec![row]);
        let (page_rows, ..) = resolve_page(&facts, Some(&q), Utc::now(), 8);
        assert_eq!(page_rows.len(), 1);
    }

    #[test]
    fn missing_payload_requires_new_snapshot_and_page_stats_stay_global() {
        let facts = Facts::new(vec![row("one", "a", 2.0), row("two", "b", 4.0)]);
        let page = [&facts.rows[0]];
        let mut payloads = HashMap::new();
        assert!(build_body(&facts, &page, &payloads, 1, 1, 50).is_none());
        payloads.insert("one".into(), json!({"name":"a"}));
        let body = build_body(&facts, &page, &payloads, 1, 1, 50).unwrap();
        assert_eq!(body["totalNodes"], 2);
        assert_eq!(body["total"], 1);
        assert_eq!(body["summary"]["median"].as_f64(), Some(3.0));
        assert_eq!(body["nodes"][0]["name"], "a");
    }

    #[test]
    fn facets_keep_empty_feature_buckets() {
        let rows = vec![row("n1", "a", 1.0)];
        let facets = compute_facets(&rows);
        assert_eq!(facets.features.len(), 3);
        assert_eq!(facets.features[0], ("tls".into(), "TLS".into(), 0));
        assert_eq!(facets.country[0].1, "美国");
    }

    #[test]
    fn query_parser_matches_contract() {
        let mut params = HashMap::new();
        params.insert("page".into(), "".into());
        params.insert("limit".into(), "999".into());
        assert!(parse_query(&params, &Limits::default()).is_err());

        params.insert("limit".into(), "20".into());
        params.insert("features".into(), "tls,udp".into());
        let q = parse_query(&params, &Limits::default()).unwrap().unwrap();
        assert_eq!(q.page, 1);
        assert_eq!(q.limit, 20);
        assert_eq!(q.features, vec![Feature::Tls, Feature::Udp]);
        assert_eq!(q.direction, Direction::Desc);

        let empty = parse_query(&HashMap::new(), &Limits::default()).unwrap();
        assert!(empty.is_none());
    }
}

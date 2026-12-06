//! Small numeric and JSON helpers shared by the modules.

use serde_json::Value;

/// Python's `round(x, n)`: correctly rounded, ties to even on the exact binary value.
/// Rust's float formatting rounds the exact decimal expansion the same way, so going
/// through the formatter reproduces Python's results (`round(0.125, 2) == 0.12`,
/// `round(2.675, 2) == 2.67`). Order prices depend on this matching.
pub fn pyround(x: f64, n: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{:.*}", n, x).parse().unwrap_or(x)
}

/// A JSON value as f64: numbers and numeric strings (Alpaca sends "12.5").
pub fn f(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// `obj[key]` as f64.
pub fn fk(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(f)
}

/// `obj[key]` as a string (numbers are stringified, null/missing is None).
pub fn sk(v: &Value, key: &str) -> Option<String> {
    match v.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

pub fn opt_num(x: Option<f64>) -> Value {
    x.filter(|v| v.is_finite()).map(Value::from).unwrap_or(Value::Null)
}

/// Python's `f"{x:,.2f}"`.
pub fn money(x: f64) -> String {
    let s = format!("{:.2}", x.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}{}.{}", if x < 0.0 { "-" } else { "" }, out, frac)
}

/// Python's `f"{x:g}"` for the share counts that appear in messages.
pub fn g(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        format!("{}", x as i64)
    } else {
        let s = format!("{:.6}", x);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// `f"{x:.0%}"`.
pub fn pct0(x: f64) -> String {
    format!("{:.0}%", x * 100.0)
}

/// Truncate to at most `n` characters (not bytes).
pub fn trunc(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pyround_matches_python() {
        // Values from CPython 3.13: round(v, 2)
        assert_eq!(pyround(0.125, 2), 0.12);
        assert_eq!(pyround(2.675, 2), 2.67);
        assert_eq!(pyround(1.005, 2), 1.0);
        assert_eq!(pyround(0.0050005, 2), 0.01);
        assert_eq!(pyround(101.125, 2), 101.12);
        assert_eq!(pyround(99.995, 2), 100.0);
        assert_eq!(pyround(0.0050005, 4), 0.005);
    }

    #[test]
    fn formats() {
        assert_eq!(money(1234567.891), "1,234,567.89");
        assert_eq!(money(-500.0), "-500.00");
        assert_eq!(money(12.0), "12.00");
        assert_eq!(g(10.0), "10");
        assert_eq!(g(2.5), "2.5");
        assert_eq!(pct0(0.555), "56%");
    }
}

//! What a `result` line of `claude -p --output-format stream-json` says a turn used.

use serde_json::Value;

/// The tokens and money one turn used, as its `result` reports them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: Option<f64>,
}

/// The tokens a result reports, and its cost. A result without readable token counts has none, whatever its cost says.
pub fn usage_of(result: &Value) -> Option<Usage> {
    let u = result["usage"].as_object()?;
    let count = |k: &str| match u.get(k) {
        None | Some(Value::Null) => Some(0),
        Some(n) => n.as_u64(),
    };
    Some(Usage {
        input_tokens: u.get("input_tokens")?.as_u64()?,
        output_tokens: u.get("output_tokens")?.as_u64()?,
        cache_creation_tokens: count("cache_creation_input_tokens")?,
        cache_read_tokens: count("cache_read_input_tokens")?,
        cost_usd: result["total_cost_usd"].as_f64().filter(|c| c.is_finite() && *c >= 0.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u64, output: u64, creation: u64, read: u64, cost: Option<f64>) -> Option<Usage> {
        Some(Usage { input_tokens: input, output_tokens: output, cache_creation_tokens: creation, cache_read_tokens: read, cost_usd: cost })
    }

    fn usage_in(line: &str) -> Option<Usage> {
        usage_of(&serde_json::from_str(line).unwrap())
    }

    #[test]
    fn a_successful_result_carries_its_usage_and_cost() {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"s1","total_cost_usd":0.0123,
            "usage":{"input_tokens":120,"output_tokens":45,"cache_creation_input_tokens":300,"cache_read_input_tokens":900}}"#;
        assert_eq!(usage_in(line), usage(120, 45, 300, 900, Some(0.0123)));
    }

    #[test]
    fn a_failed_result_keeps_its_usage() {
        let line = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"usage":{"input_tokens":7,"output_tokens":2}}"#;
        assert_eq!(usage_in(line), usage(7, 2, 0, 0, None));
    }

    #[test]
    fn a_result_without_usage_has_none() {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"s1","total_cost_usd":0.5}"#;
        assert_eq!(usage_in(line), None);
    }

    #[test]
    fn malformed_usage_reads_as_none_without_panicking() {
        for usage in [
            r#""lots""#,
            r#"[1,2]"#,
            r#"{"input_tokens":"12","output_tokens":3}"#,
            r#"{"input_tokens":-1,"output_tokens":3}"#,
            r#"{"output_tokens":3}"#,
            r#"{"input_tokens":1,"output_tokens":3,"cache_read_input_tokens":"x"}"#,
            r#"null"#,
        ] {
            let line = format!(r#"{{"type":"result","subtype":"success","is_error":false,"usage":{usage}}}"#);
            assert_eq!(usage_in(&line), None, "{usage}");
        }
        let odd_cost = r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":"free","usage":{"input_tokens":1,"output_tokens":2,"cache_read_input_tokens":null}}"#;
        assert_eq!(usage_in(odd_cost), usage(1, 2, 0, 0, None));
    }
}

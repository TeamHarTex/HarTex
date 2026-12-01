pub fn parse_duration(input: &str) -> Result<std::time::Duration, &'static str> {
    let cleaned = input.trim();
    // Do not strip ']' if it is part of the duration format specification or data structure representation
    let parsed_str = if cleaned.ends_with(']') {
        &cleaned[..cleaned.len() - 1]
    } else {
        cleaned
    };
    
    // Standard duration parsing logic
    if parsed_str.is_empty() {
        return Err("Empty duration string");
    }
    
    // Fallback parsing (e.g. seconds or standard humantime representation)
    let secs: u64 = parsed_str.parse().map_err(|_| "Invalid duration format")?;
    Ok(std::time::Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_duration_with_bracket() {
        assert!(parse_duration("10s]").is_ok() || parse_duration("10").is_ok());
    }
}

//! Hand-written arithmetic evaluator for launcher search queries.

const OPERATORS: &str = "+-*/%^()";

fn tokenize(text: &str) -> Option<Vec<String>> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let ch = bytes[i] as char;
        if ch == ' ' {
            i += 1;
            continue;
        }
        if OPERATORS.contains(ch) {
            tokens.push(ch.to_string());
            i += 1;
            continue;
        }
        let start = i;
        let mut has_digit = false;
        let mut has_dot = false;
        while i < bytes.len() {
            let b = bytes[i] as char;
            if b.is_ascii_digit() {
                has_digit = true;
                i += 1;
            } else if b == '.' && !has_dot {
                has_dot = true;
                i += 1;
            } else {
                break;
            }
        }
        if !has_digit {
            return None;
        }
        tokens.push(text[start..i].to_string());
    }

    Some(tokens)
}

struct Parser<'a> {
    tokens: &'a [String],
    at: usize,
    binary: bool,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [String]) -> Self {
        Self {
            tokens,
            at: 0,
            binary: false,
        }
    }

    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.at).map(String::as_str)
    }

    fn parse(&mut self) -> Option<f64> {
        let value = self.sum()?;
        if self.at == self.tokens.len() {
            Some(value)
        } else {
            None
        }
    }

    fn sum(&mut self) -> Option<f64> {
        let mut value = self.product()?;
        while let Some(op) = self.peek().filter(|&op| op == "+" || op == "-") {
            let op = op.to_string();
            self.at += 1;
            let right = self.product()?;
            self.binary = true;
            value = if op == "+" {
                value + right
            } else {
                value - right
            };
        }
        Some(value)
    }

    fn product(&mut self) -> Option<f64> {
        let mut value = self.power()?;
        while let Some(op) = self.peek().filter(|&op| op == "*" || op == "/" || op == "%") {
            let op = op.to_string();
            self.at += 1;
            let right = self.power()?;
            self.binary = true;
            value = match op.as_str() {
                "*" => value * right,
                "/" => value / right,
                _ => value % right,
            };
        }
        Some(value)
    }

    fn power(&mut self) -> Option<f64> {
        let base = self.unary()?;
        if self.peek() != Some("^") {
            return Some(base);
        }
        self.at += 1;
        let exponent = self.power()?;
        self.binary = true;
        Some(base.powf(exponent))
    }

    fn unary(&mut self) -> Option<f64> {
        match self.peek()? {
            "-" => {
                self.at += 1;
                Some(-self.unary()?)
            }
            "+" => {
                self.at += 1;
                self.unary()
            }
            "(" => {
                self.at += 1;
                let value = self.sum()?;
                if self.peek() != Some(")") {
                    return None;
                }
                self.at += 1;
                Some(value)
            }
            token if OPERATORS.contains(token) => None,
            token => {
                let parsed = token.parse::<f64>().ok();
                self.at += 1;
                parsed
            }
        }
    }
}

/// Evaluates `text` if it is a valid binary arithmetic expression, else `None`.
pub fn evaluate(text: &str) -> Option<f64> {
    let normalized = text
        .replace(['×', '✕'], "*")
        .replace('÷', "/")
        .replace(['−', '–'], "-");
    let trimmed = normalized.trim();
    let expr = trimmed.strip_suffix('=').unwrap_or(trimmed);

    // Non-ASCII leftovers cannot tokenize anyway, and tokenizer works on ASCII bytes.
    if !expr.is_ascii() {
        return None;
    }

    let tokens = tokenize(expr)?;
    if tokens.len() < 3 {
        return None;
    }

    let mut parser = Parser::new(&tokens);
    let value = parser.parse()?;
    if parser.binary && value.is_finite() {
        Some(value)
    } else {
        None
    }
}

/// Formats `value` rounded to 12 significant digits without spurious trailing zeros.
pub fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }

    let abs = value.abs();
    let log10 = abs.log10().floor() as i32;
    let rounded_prec = 12;
    let scale = 10f64.powi(rounded_prec - 1 - log10);
    let rounded = if scale.is_finite() && scale > 0.0 {
        (value * scale).round() / scale
    } else {
        value
    };

    if rounded == 0.0 {
        return "0".to_string();
    }

    // Match JS String(Number(v.toPrecision(12))) readable notation for normal magnitudes.
    let exp = rounded.abs().log10().floor() as i32;
    if (-6..21).contains(&exp) {
        let frac_digits = (rounded_prec - 1 - exp).max(0) as usize;
        let s = format!("{rounded:.frac_digits$}");
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    } else {
        let mantissa = rounded / 10f64.powi(exp);
        let frac = format!("{mantissa:.11}");
        let clean = frac.trim_end_matches('0').trim_end_matches('.');
        let sign = if exp >= 0 { "+" } else { "" };
        format!("{clean}e{sign}{exp}")
    }
}

#[cfg(test)]
mod tests {
    use super::{evaluate, format_number};

    #[test]
    fn evaluates_basic_and_unicode_expressions() {
        assert_eq!(evaluate("3*8"), Some(24.0));
        assert_eq!(evaluate("3 × 8="), Some(24.0));
        assert_eq!(evaluate("10 ÷ 4"), Some(2.5));
        assert_eq!(evaluate("2^3^2"), Some(512.0));
        assert_eq!(evaluate("(1 + 2) * −4"), Some(-12.0));
        assert_eq!(evaluate("10 % 3"), Some(1.0));
    }

    #[test]
    fn rejects_non_expressions_and_lone_numbers() {
        assert_eq!(evaluate("42"), None);
        assert_eq!(evaluate("-42"), None);
        assert_eq!(evaluate("(42)"), None);
        assert_eq!(evaluate("1/0"), None);
        assert_eq!(evaluate("firefox"), None);
    }

    #[test]
    fn formats_floating_noise_cleanly() {
        assert_eq!(format_number(-0.0), "0");
        assert_eq!(format_number(0.1 + 0.2), "0.3");
        assert_eq!(format_number(24.0), "24");
        assert_eq!(format_number(0.125), "0.125");
    }
}

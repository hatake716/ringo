//! Recursive-descent mathematical expression parser and evaluator.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AngleMode {
    Deg,
    Rad,
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() || c == ',' {
            i += 1;
            continue;
        }
        match c {
            '+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            '-' | '−' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            '*' | '×' | '·' => {
                tokens.push(Token::Star);
                i += 1;
            }
            '/' | '÷' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            '%' => {
                tokens.push(Token::Percent);
                i += 1;
            }
            '^' => {
                tokens.push(Token::Caret);
                i += 1;
            }
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            'π' => {
                tokens.push(Token::Ident("pi".to_string()));
                i += 1;
            }
            '√' => {
                tokens.push(Token::Ident("sqrt".to_string()));
                i += 1;
            }
            '0'..='9' | '.' => {
                let start = i;
                let mut seen_dot = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch.is_ascii_digit() {
                        i += 1;
                    } else if ch == '.' && !seen_dot {
                        seen_dot = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                    let exp_start = i;
                    i += 1;
                    if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
                        i += 1;
                    }
                    let digits_start = i;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == digits_start {
                        // Not an exponent; rewind so `e` parses as Euler's constant
                        i = exp_start;
                    }
                }
                let s: String = chars[start..i].iter().collect();
                let val = s
                    .parse::<f64>()
                    .map_err(|_| format!("無効な数値です: {s}"))?;
                tokens.push(Token::Num(val));
            }
            ch if ch.is_ascii_alphabetic() || ch == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let name: String = chars[start..i].iter().collect();
                tokens.push(Token::Ident(name.to_ascii_lowercase()));
            }
            other => {
                return Err(format!("無効な文字です: {other}"));
            }
        }
    }

    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    angle: AngleMode,
    ans: f64,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos).cloned();
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn to_rad(&self, x: f64) -> f64 {
        match self.angle {
            AngleMode::Deg => x.to_radians(),
            AngleMode::Rad => x,
        }
    }

    fn from_rad(&self, x: f64) -> f64 {
        match self.angle {
            AngleMode::Deg => x.to_degrees(),
            AngleMode::Rad => x,
        }
    }

    fn parse_expr(&mut self) -> Result<f64, String> {
        let mut left = self.parse_term()?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Plus => {
                    self.next();
                    left += self.parse_term()?;
                }
                Token::Minus => {
                    self.next();
                    left -= self.parse_term()?;
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<f64, String> {
        let mut left = self.parse_unary()?;
        loop {
            match self.peek() {
                Some(Token::Star) => {
                    self.next();
                    left *= self.parse_unary()?;
                }
                Some(Token::Slash) => {
                    self.next();
                    let right = self.parse_unary()?;
                    if right == 0.0 {
                        return Err("0 で割ることはできません".to_string());
                    }
                    left /= right;
                }
                Some(Token::Percent) => {
                    self.next();
                    let right = self.parse_unary()?;
                    if right == 0.0 {
                        return Err("0 で割ることはできません".to_string());
                    }
                    left %= right;
                }
                // Implicit multiplication like `2pi`, `2(3+4)`, `(2)(3)`
                Some(Token::LParen) | Some(Token::Ident(_)) => {
                    left *= self.parse_unary()?;
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<f64, String> {
        match self.peek() {
            Some(Token::Plus) => {
                self.next();
                self.parse_unary()
            }
            Some(Token::Minus) => {
                self.next();
                Ok(-self.parse_unary()?)
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> Result<f64, String> {
        let base = self.parse_primary()?;
        if let Some(Token::Caret) = self.peek() {
            self.next();
            let exp = self.parse_unary()?;
            let res = base.powf(exp);
            if !res.is_finite() {
                return Err("計算結果が範囲外です".to_string());
            }
            Ok(res)
        } else {
            Ok(base)
        }
    }

    fn parse_primary(&mut self) -> Result<f64, String> {
        let tok = self
            .next()
            .ok_or_else(|| "式が途中で終わっています".to_string())?;
        match tok {
            Token::Num(v) => Ok(v),
            Token::LParen => {
                let val = self.parse_expr()?;
                match self.next() {
                    Some(Token::RParen) => Ok(val),
                    _ => Err("閉じ括弧 ')' がありません".to_string()),
                }
            }
            Token::Ident(name) => {
                match name.as_str() {
                    "pi" => return Ok(std::f64::consts::PI),
                    "e" => return Ok(std::f64::consts::E),
                    "ans" => return Ok(self.ans),
                    _ => {}
                }
                let arg = if let Some(Token::LParen) = self.peek() {
                    self.next();
                    let v = self.parse_expr()?;
                    match self.next() {
                        Some(Token::RParen) => v,
                        _ => return Err(format!("関数 {name} の閉じ括弧 ')' がありません")),
                    }
                } else {
                    self.parse_unary()?
                };
                let res = match name.as_str() {
                    "sin" => self.to_rad(arg).sin(),
                    "cos" => self.to_rad(arg).cos(),
                    "tan" => self.to_rad(arg).tan(),
                    "asin" => self.from_rad(arg.asin()),
                    "acos" => self.from_rad(arg.acos()),
                    "atan" => self.from_rad(arg.atan()),
                    "sqrt" => {
                        if arg < 0.0 {
                            return Err("負の数の平方根は計算できません".to_string());
                        }
                        arg.sqrt()
                    }
                    "cbrt" => arg.cbrt(),
                    "ln" => {
                        if arg <= 0.0 {
                            return Err("ln の引数は正の数である必要があります".to_string());
                        }
                        arg.ln()
                    }
                    "log" | "log10" => {
                        if arg <= 0.0 {
                            return Err("log の引数は正の数である必要があります".to_string());
                        }
                        arg.log10()
                    }
                    "abs" => arg.abs(),
                    "floor" => arg.floor(),
                    "ceil" => arg.ceil(),
                    "round" => arg.round(),
                    "exp" => arg.exp(),
                    other => return Err(format!("未知の関数または定数です: {other}")),
                };
                if !res.is_finite() {
                    return Err("計算結果が範囲外です".to_string());
                }
                Ok(res)
            }
            _ => Err("式の構文が正しくありません".to_string()),
        }
    }
}

pub fn evaluate(expr: &str, angle: AngleMode, ans: f64) -> Result<f64, String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err("式を入力してください".to_string());
    }
    let tokens = tokenize(trimmed)?;
    if tokens.is_empty() {
        return Err("式を入力してください".to_string());
    }
    let mut parser = Parser {
        tokens,
        pos: 0,
        angle,
        ans,
    };
    let val = parser.parse_expr()?;
    if parser.pos < parser.tokens.len() {
        return Err("式の末尾に余分な要素があります".to_string());
    }
    if !val.is_finite() {
        return Err("計算結果が範囲外です".to_string());
    }
    // Eliminate -0.0 and tiny floating-point dust near zero
    let cleaned = if val == 0.0 || val.abs() < 1e-14 {
        0.0
    } else {
        val
    };
    Ok(cleaned)
}

pub fn format_number(val: f64) -> String {
    if !val.is_finite() {
        return "エラー".to_string();
    }
    let v = if val == 0.0 || val.abs() < 1e-14 {
        0.0
    } else {
        val
    };
    if v != 0.0 && (v.abs() >= 1e12 || v.abs() < 1e-8) {
        let s = format!("{v:.8e}");
        return s;
    }
    let rounded = format!("{v:.10}");
    let trimmed = rounded.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_arithmetic_and_precedence() {
        assert_eq!(evaluate("1 + 2 * 3", AngleMode::Deg, 0.0).unwrap(), 7.0);
        assert_eq!(evaluate("(1 + 2) * 3", AngleMode::Deg, 0.0).unwrap(), 9.0);
        assert_eq!(evaluate("10 ÷ 4", AngleMode::Deg, 0.0).unwrap(), 2.5);
        assert_eq!(evaluate("6 × 7", AngleMode::Deg, 0.0).unwrap(), 42.0);
        assert_eq!(evaluate("10 % 3", AngleMode::Deg, 0.0).unwrap(), 1.0);
        assert_eq!(evaluate("2^3^2", AngleMode::Deg, 0.0).unwrap(), 512.0);
        assert_eq!(evaluate("-5 + 8", AngleMode::Deg, 0.0).unwrap(), 3.0);
        assert_eq!(evaluate("2(3+4)", AngleMode::Deg, 0.0).unwrap(), 14.0);
    }

    #[test]
    fn scientific_functions_and_constants() {
        let s = evaluate("sin(30)", AngleMode::Deg, 0.0).unwrap();
        assert!((s - 0.5).abs() < 1e-9);
        let r = evaluate("cos(pi)", AngleMode::Rad, 0.0).unwrap();
        assert!((r + 1.0).abs() < 1e-9);
        assert!((evaluate("sqrt(144)", AngleMode::Deg, 0.0).unwrap() - 12.0).abs() < 1e-9);
        assert!((evaluate("ln(e^3)", AngleMode::Deg, 0.0).unwrap() - 3.0).abs() < 1e-9);
        assert!((evaluate("log(1000)", AngleMode::Deg, 0.0).unwrap() - 3.0).abs() < 1e-9);
        assert_eq!(evaluate("ans * 2", AngleMode::Deg, 21.0).unwrap(), 42.0);
    }

    #[test]
    fn error_handling_and_formatting() {
        assert!(evaluate("1 / 0", AngleMode::Deg, 0.0).is_err());
        assert!(evaluate("sqrt(-1)", AngleMode::Deg, 0.0).is_err());
        assert!(evaluate("(1 + 2", AngleMode::Deg, 0.0).is_err());
        assert!(evaluate("", AngleMode::Deg, 0.0).is_err());
        assert_eq!(format_number(42.0), "42");
        assert_eq!(format_number(2.5), "2.5");
        assert_eq!(format_number(-0.0), "0");
        assert_eq!(format_number(0.1 + 0.2), "0.3");
    }
}

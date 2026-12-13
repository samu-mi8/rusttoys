//! Inline calculator: a small recursive-descent evaluator for the launcher.
//!
//! Supports `+ - * / % ^`, parentheses, unary signs, `,` or `.` as decimal separator,
//! the constants `pi` and `e`, and common one-argument functions.

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Op(char),
}

fn tokenize(s: &str) -> Option<Vec<Tok>> {
    let mut out = Vec::new();
    let mut it = s.chars().peekable();
    while let Some(&c) = it.peek() {
        if c.is_whitespace() {
            it.next();
        } else if c.is_ascii_digit() || c == '.' || c == ',' {
            let mut n = String::new();
            while let Some(&d) = it.peek() {
                if d.is_ascii_digit() {
                    n.push(d);
                } else if d == '.' || d == ',' {
                    n.push('.');
                } else {
                    break;
                }
                it.next();
            }
            out.push(Tok::Num(n.parse().ok()?));
        } else if c.is_alphabetic() {
            let mut id = String::new();
            while let Some(&d) = it.peek() {
                if !d.is_alphanumeric() {
                    break;
                }
                id.push(d.to_ascii_lowercase());
                it.next();
            }
            out.push(Tok::Ident(id));
        } else {
            let op = match c {
                '×' => '*',
                '÷' | ':' => '/',
                '+' | '-' | '*' | '/' | '%' | '^' | '(' | ')' => c,
                _ => return None,
            };
            out.push(Tok::Op(op));
            it.next();
        }
    }
    Some(out)
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    /// True once an operator or function was used: a bare number is not a calculation.
    computed: bool,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn eat(&mut self, op: char) -> bool {
        if self.peek() == Some(&Tok::Op(op)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expr(&mut self) -> Option<f64> {
        let mut v = self.term()?;
        loop {
            if self.eat('+') {
                v += self.term()?;
            } else if self.eat('-') {
                v -= self.term()?;
            } else {
                return Some(v);
            }
            self.computed = true;
        }
    }

    fn term(&mut self) -> Option<f64> {
        let mut v = self.power()?;
        loop {
            if self.eat('*') {
                v *= self.power()?;
            } else if self.eat('/') {
                v /= self.power()?;
            } else if self.eat('%') {
                v %= self.power()?;
            } else {
                return Some(v);
            }
            self.computed = true;
        }
    }

    fn power(&mut self) -> Option<f64> {
        let base = self.unary()?;
        if self.eat('^') {
            self.computed = true;
            // Right-associative: 2^3^2 = 2^9.
            return Some(base.powf(self.power()?));
        }
        Some(base)
    }

    fn unary(&mut self) -> Option<f64> {
        if self.eat('-') {
            return Some(-self.unary()?);
        }
        if self.eat('+') {
            return self.unary();
        }
        self.primary()
    }

    fn primary(&mut self) -> Option<f64> {
        match self.toks.get(self.pos).cloned()? {
            Tok::Num(n) => {
                self.pos += 1;
                Some(n)
            }
            Tok::Op('(') => {
                self.pos += 1;
                let v = self.expr()?;
                self.eat(')'); // tolerate a missing closing paren while typing
                Some(v)
            }
            Tok::Ident(id) => {
                self.pos += 1;
                self.computed = true;
                match id.as_str() {
                    "pi" | "π" => return Some(std::f64::consts::PI),
                    "e" => return Some(std::f64::consts::E),
                    _ => {}
                }
                let f: fn(f64) -> f64 = match id.as_str() {
                    "sqrt" | "rad" => f64::sqrt,
                    "sin" => f64::sin,
                    "cos" => f64::cos,
                    "tan" => f64::tan,
                    "ln" => f64::ln,
                    "log" => f64::log10,
                    "abs" => f64::abs,
                    "round" => f64::round,
                    "floor" => f64::floor,
                    "ceil" => f64::ceil,
                    _ => return None,
                };
                Some(f(self.primary()?))
            }
            Tok::Op(_) => None,
        }
    }
}

/// Evaluates `input` if it looks like a calculation (not a bare number or a word).
pub fn eval(input: &str) -> Option<f64> {
    let toks = tokenize(input.trim())?;
    if !toks.iter().any(|t| matches!(t, Tok::Num(_))) && !input.contains("pi") {
        return None;
    }
    let mut p = Parser {
        toks,
        pos: 0,
        computed: false,
    };
    let v = p.expr()?;
    (p.pos == p.toks.len() && p.computed && v.is_finite()).then_some(v)
}

/// Formats a result compactly, using `,` as decimal separator when `comma` is set.
pub fn format(v: f64, comma: bool) -> String {
    let s = if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{:.10}", v);
        let s = s.trim_end_matches('0').trim_end_matches('.');
        s.to_string()
    };
    if comma {
        s.replace('.', ",")
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic() {
        assert_eq!(eval("1+2*3"), Some(7.0));
        assert_eq!(eval("(1+2)*3"), Some(9.0));
        assert_eq!(eval("2^3^2"), Some(512.0));
        assert_eq!(eval("-2^2"), Some(4.0)); // unary minus binds tighter than ^
        assert_eq!(eval("10 % 4"), Some(2.0));
        assert_eq!(eval("1,5*2"), Some(3.0));
        assert_eq!(eval("sqrt 16 + 1"), Some(5.0));
        assert_eq!(eval("(2+3"), Some(5.0));
    }

    #[test]
    fn not_a_calculation() {
        assert_eq!(eval("42"), None);
        assert_eq!(eval("chrome"), None);
        assert_eq!(eval("1/0"), None);
        assert_eq!(eval("2+"), None);
    }

    #[test]
    fn formatting() {
        assert_eq!(format(7.0, false), "7");
        assert_eq!(format(0.1 + 0.2, false), "0.3");
        assert_eq!(format(2.5, true), "2,5");
    }
}

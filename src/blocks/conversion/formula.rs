//! Formulas of algebraic conversions (`cc_type` 3).

use std::f64::consts;

/// A parsed formula in reverse Polish notation.
///
/// Supports numbers, `+ - * / %`, the power operators `^` and `**`,
/// parentheses, the constants `pi`, `e`, `inf` and `nan`, and the functions
/// below (in any case, like the constants but `e`). The variable is `X`; `X1`
/// (MDF 3 files) and `x` are accepted too.
///
/// Neither parsing nor evaluation recurses, so nesting is not limited.
#[derive(Debug)]
pub(super) struct Formula {
    code: Vec<Op>,
    /// Most values on the stack at once.
    depth: usize,
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Number(f64),
    X,
    Negate,
    Binary(Binary),
    Call(fn(f64) -> f64),
    Atan2,
    /// The largest / smallest of this many arguments.
    Max(usize),
    Min(usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Binary {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Power,
}

impl Binary {
    fn precedence(self) -> u8 {
        match self {
            Binary::Add | Binary::Subtract => 1,
            Binary::Multiply | Binary::Divide | Binary::Remainder => 2,
            // 3: negation, so that -2^2 is -4.
            Binary::Power => 4,
        }
    }

    fn apply(self, a: f64, b: f64) -> f64 {
        match self {
            Binary::Add => a + b,
            Binary::Subtract => a - b,
            Binary::Multiply => a * b,
            Binary::Divide => a / b,
            Binary::Remainder => a % b,
            Binary::Power => a.powf(b),
        }
    }
}

/// What the parser has seen but not yet completed.
#[derive(Clone, Copy)]
enum Pending {
    Negate,
    Binary(Binary),
    Parenthesis,
    /// A function and the number of commas so far.
    Call(Function, usize),
}

#[derive(Clone, Copy)]
enum Function {
    One(fn(f64) -> f64),
    Power,
    Atan2,
    Max,
    Min,
}

impl Function {
    fn named(name: &str) -> Option<Self> {
        Some(Function::One(match name.to_ascii_lowercase().as_str() {
            "sqrt" => f64::sqrt,
            "exp" => f64::exp,
            // `log` is the natural logarithm, as in asammdf (and C).
            "ln" | "log" => f64::ln,
            "log10" => f64::log10,
            "log2" => f64::log2,
            "log1p" => f64::ln_1p,
            "expm1" => f64::exp_m1,
            "abs" => f64::abs,
            "sin" => f64::sin,
            "cos" => f64::cos,
            "tan" => f64::tan,
            "asin" | "arcsin" => f64::asin,
            "acos" | "arccos" => f64::acos,
            "atan" | "arctan" => f64::atan,
            "sinh" => f64::sinh,
            "cosh" => f64::cosh,
            "tanh" => f64::tanh,
            "asinh" | "arcsinh" => f64::asinh,
            "acosh" | "arccosh" => f64::acosh,
            "atanh" | "arctanh" => f64::atanh,
            "floor" => f64::floor,
            "ceil" => f64::ceil,
            "round" => f64::round,
            "trunc" => f64::trunc,
            "signum" => f64::signum,
            // Unlike `signum`, 0 for a zero.
            "sign" | "sgn" => |x| if x == 0.0 { 0.0 } else { x.signum() },
            "pow" => return Some(Function::Power),
            "atan2" | "arctan2" => return Some(Function::Atan2),
            "max" => return Some(Function::Max),
            "min" => return Some(Function::Min),
            _ => return None,
        }))
    }

    fn with_arguments(self, count: usize) -> Option<Op> {
        match (self, count) {
            (Function::One(f), 1) => Some(Op::Call(f)),
            (Function::Power, 2) => Some(Op::Binary(Binary::Power)),
            (Function::Atan2, 2) => Some(Op::Atan2),
            (Function::Max, n) => Some(Op::Max(n)),
            (Function::Min, n) => Some(Op::Min(n)),
            _ => None,
        }
    }
}

impl Formula {
    /// `None` when `text` is not a valid formula.
    pub(super) fn parse(text: &str) -> Option<Self> {
        let mut code = Vec::new();
        let mut pending = Vec::new();
        // Whether a value (or a sign, a function, "(") must come next.
        let mut value_next = true;
        let mut rest = text.trim_start();
        while let Some(first) = rest.chars().next() {
            let mut len = first.len_utf8();
            if value_next {
                match first {
                    '0'..='9' | '.' => {
                        len = number_len(rest);
                        code.push(Op::Number(rest[..len].parse().ok()?));
                        value_next = false;
                    }
                    'a'..='z' | 'A'..='Z' | '_' => {
                        len = rest
                            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .unwrap_or(rest.len());
                        let (name, after) = rest.split_at(len);
                        if let Some(arguments) = after.trim_start().strip_prefix('(') {
                            pending.push(Pending::Call(Function::named(name)?, 0));
                            len = rest.len() - arguments.len();
                        } else {
                            code.push(match name {
                                "X" | "X1" | "x" => Op::X,
                                "e" => Op::Number(consts::E),
                                _ if name.eq_ignore_ascii_case("pi") => Op::Number(consts::PI),
                                _ if name.eq_ignore_ascii_case("inf") => Op::Number(f64::INFINITY),
                                _ if name.eq_ignore_ascii_case("nan") => Op::Number(f64::NAN),
                                _ => return None,
                            });
                            value_next = false;
                        }
                    }
                    '(' => pending.push(Pending::Parenthesis),
                    '-' => pending.push(Pending::Negate),
                    '+' => {}
                    _ => return None,
                }
            } else {
                let operator = match first {
                    '*' if rest.starts_with("**") => {
                        len = 2;
                        Binary::Power
                    }
                    '+' => Binary::Add,
                    '-' => Binary::Subtract,
                    '*' => Binary::Multiply,
                    '/' => Binary::Divide,
                    '%' => Binary::Remainder,
                    '^' => Binary::Power,
                    ')' => {
                        complete(&mut pending, &mut code, 0);
                        // Anything else is the matching parenthesis.
                        if let Pending::Call(function, commas) = pending.pop()? {
                            code.push(function.with_arguments(commas + 1)?);
                        }
                        rest = rest[1..].trim_start();
                        continue;
                    }
                    ',' => {
                        complete(&mut pending, &mut code, 0);
                        match pending.last_mut()? {
                            Pending::Call(_, commas) => *commas += 1,
                            _ => return None,
                        }
                        value_next = true;
                        rest = rest[1..].trim_start();
                        continue;
                    }
                    _ => return None,
                };
                // Powers group from the right, everything else from the left.
                let binding = operator.precedence() + u8::from(operator == Binary::Power);
                complete(&mut pending, &mut code, binding);
                pending.push(Pending::Binary(operator));
                value_next = true;
            }
            rest = rest[len..].trim_start();
        }
        complete(&mut pending, &mut code, 0);
        if value_next || !pending.is_empty() {
            return None;
        }
        let depth = stack_depth(&code);
        Some(Formula { code, depth })
    }

    /// The value at `X = x`.
    pub(super) fn eval(&self, x: f64) -> f64 {
        let mut small = [0.0; 16];
        if self.depth <= small.len() {
            self.run(x, &mut small)
        } else {
            self.run(x, &mut vec![0.0; self.depth])
        }
    }

    fn run(&self, x: f64, stack: &mut [f64]) -> f64 {
        let mut n = 0; // values on the stack
        for op in &self.code {
            n -= op.arguments();
            stack[n] = match *op {
                Op::Number(value) => value,
                Op::X => x,
                Op::Negate => -stack[n],
                Op::Binary(operator) => operator.apply(stack[n], stack[n + 1]),
                Op::Call(f) => f(stack[n]),
                Op::Atan2 => stack[n].atan2(stack[n + 1]),
                Op::Max(count) => stack[n..n + count].iter().copied().fold(f64::NEG_INFINITY, f64::max),
                Op::Min(count) => stack[n..n + count].iter().copied().fold(f64::INFINITY, f64::min),
            };
            n += 1;
        }
        stack[0]
    }
}

impl Op {
    fn arguments(self) -> usize {
        match self {
            Op::Number(_) | Op::X => 0,
            Op::Negate | Op::Call(_) => 1,
            Op::Binary(_) | Op::Atan2 => 2,
            Op::Max(count) | Op::Min(count) => count,
        }
    }
}

/// Emit the pending operators that bind at least as strongly as `binding`,
/// back to the innermost open parenthesis.
fn complete(pending: &mut Vec<Pending>, code: &mut Vec<Op>, binding: u8) {
    while let Some(&last) = pending.last() {
        let (op, precedence) = match last {
            Pending::Negate => (Op::Negate, 3),
            Pending::Binary(b) => (Op::Binary(b), b.precedence()),
            Pending::Parenthesis | Pending::Call(..) => return,
        };
        if precedence < binding {
            return;
        }
        code.push(op);
        pending.pop();
    }
}

fn stack_depth(code: &[Op]) -> usize {
    let (mut n, mut most) = (0, 0);
    for op in code {
        n = n + 1 - op.arguments();
        most = most.max(n);
    }
    most
}

/// Length of the number `text` starts with, e.g. `12`, `1.`, `.5`, `1.5e-3`.
fn number_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let digits = |from: usize| bytes[from..].iter().take_while(|b| b.is_ascii_digit()).count();
    let mut len = digits(0);
    if bytes.get(len) == Some(&b'.') {
        len += 1 + digits(len + 1);
    }
    if matches!(bytes.get(len), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(len + 1), Some(b'+' | b'-')));
        let exponent = digits(len + 1 + sign);
        if exponent > 0 {
            len += 1 + sign + exponent;
        }
    }
    len
}

#[cfg(test)]
mod tests {
    use super::Formula;

    fn at_2(text: &str) -> Option<f64> {
        Formula::parse(text).map(|f| f.eval(2.0))
    }

    #[test]
    fn precedence_and_grouping() {
        for (text, want) in [
            ("X", 2.0),
            (" X1 * 2 + 1 ", 5.0),
            ("x+1", 3.0),
            ("1 - 2 - 3", -4.0),
            ("16/4/2", 2.0),
            ("-X^2", -4.0),
            ("2^-1", 0.5),
            ("2^3^2", 512.0),
            ("X**3*2", 16.0),
            ("2*-3", -6.0),
            ("--X", 2.0),
            ("+X", 2.0),
            ("7 % 4", 3.0),
            ("(1+X)*3", 9.0),
            ("1.5e1 + .5 + 1.", 16.5),
            ("max(1, X, -5) - min(3, X*4)", -1.0),
            ("atan2 (0, 1) + sqrt(abs(-X*8))", 4.0),
            ("ln(e^X)", 2.0),
            ("pow(X, 3)", 8.0),
            ("SQRT(X*8) + Abs(-X)", 6.0),
            ("log2(X) + log1p(0) + expm1(0)", 1.0),
            ("arcsin(0) + arctan2(0, 1) + arccos(1)", 0.0),
            ("sign(-X) + sgn(0) + trunc(2.7)", 1.0),
            ("cos(PI)", -1.0),
            ("X * INF", f64::INFINITY),
        ] {
            assert_eq!(at_2(text), Some(want), "{text}");
        }
    }

    #[test]
    fn nan_constant() {
        assert!(at_2("X + NaN").unwrap().is_nan());
    }

    #[test]
    fn invalid_formulas() {
        for text in [
            "",
            " ",
            "(",
            ")",
            "()",
            "X X",
            "2X",
            "X+",
            "*X",
            "(X",
            "X)",
            "sin",
            "sin()",
            "sin(1,2)",
            "atan2(1)",
            "max()",
            "pow(X)",
            "pow(1,2,3)",
            "max(1,)",
            "(1,2)",
            "1,2",
            "foo(X)",
            "Y",
            "X & 1",
            "1..2",
            ".",
            "X²",
            "é",
            "1e",
        ] {
            assert_eq!(at_2(text), None, "{text}");
        }
    }

    #[test]
    fn nesting_does_not_overflow_the_stack() {
        let n = 1_000_000;
        assert_eq!(at_2(&format!("{}X{}", "(".repeat(n), ")".repeat(n))), Some(2.0));
        assert_eq!(at_2(&format!("{}X", "-".repeat(n))), Some(2.0));
        assert_eq!(
            at_2(&format!("{}X{}", "1+(".repeat(n), ")".repeat(n))),
            Some(1_000_002.0)
        );
    }
}

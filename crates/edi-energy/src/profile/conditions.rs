//! AHB statuses and the Bedingungen they cite.
//!
//! A status is `Muss`, `Soll` or `Kann` (on a segment or group) or the operand
//! `X`, `M`, `S` or `K` (on a data element or code), optionally followed by a
//! Bedingung expression such as `[10]`, `[7] ∧ ([577] ⊻ [UB1])`. The
//! expression's operands are Bedingungen numbers whose meaning Allgemeine
//! Festlegungen 6.1d Kap. 6.4 fixes by range:
//!
//! | range | kind | receiver-checkable |
//! |---|---|---|
//! | `[1]`–`[499]` | Voraussetzung | yes — from the message content |
//! | `[500]`–`[899]` | Hinweis | never binds |
//! | `[901]`–`[999]` | Formatbedingung | does not gate presence |
//! | `[2000]`–`[2499]` | Wiederholbarkeit | does not gate presence |
//! | `[UB1]`–`[UB3]` | Zeitpunktangabe | does not gate presence |
//! | `[nPa..b]` | Paket | yes — through its Paketvoraussetzung |
//!
//! A Paket citation is a macro: `[2P0..1]` stands for the Paketvoraussetzung
//! the AHB's Paketübersicht prints for `2P`, which is an expression of the
//! same shape (Kap. 6.9.1). The `a..b` suffix is the Paketmerkmal, the
//! minimal and maximal repetition of the marked Qualifier/Code within the
//! Paket (Kap. 6.9.2); [`Paket`] reads it.
//!
//! A Voraussetzung is checkable by definition ("werden nur Informationen
//! verwendet, die an anderer Stelle im Anwendungsfall vorhanden sind", Kap.
//! 6.5); [`Voraussetzung::parse`] reads the shapes the AHBs use — the
//! presence or absence of a segment with given qualifiers, a data element with
//! a given value, a repetition count — and anything it cannot read evaluates
//! to [`Truth::Unknown`], which never causes a rejection.

use std::fmt;

/// The AHB status word or operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    /// The information is always to be given.
    Muss,
    /// Needed for business reasons; the sender decides.
    Soll,
    /// At the sender's discretion.
    Kann,
    /// Operand `X` — used as the segment's status says.
    X,
    /// Operand `M` — Muss, with a condition.
    M,
    /// Operand `S` — Soll.
    S,
    /// Operand `K` — Kann.
    K,
}

impl StatusKind {
    fn parse_word(word: &str) -> Option<Self> {
        Some(match word {
            "Muss" => Self::Muss,
            "Soll" => Self::Soll,
            "Kann" => Self::Kann,
            "X" => Self::X,
            "M" => Self::M,
            "S" => Self::S,
            "K" => Self::K,
            _ => return None,
        })
    }

    /// Whether the receiver may reject on this status's condition.
    ///
    /// Only `Muss`/`M`/`X` conditions are checkable from the message; a
    /// Soll- or Kann-Bedingung depends on what the sender knows (Kap. 6.5).
    #[must_use]
    pub fn is_receiver_checkable(self) -> bool {
        matches!(self, Self::Muss | Self::M | Self::X)
    }

    /// The word as printed.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Muss => "Muss",
            Self::Soll => "Soll",
            Self::Kann => "Kann",
            Self::X => "X",
            Self::M => "M",
            Self::S => "S",
            Self::K => "K",
        }
    }
}

/// A parsed status: the word and its expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The status word or operand.
    pub kind: StatusKind,
    /// The Bedingung expression, if any.
    pub expr: Option<Expr>,
}

impl Status {
    /// Parse `Muss [10] ∧ [11]`, `X`, `M [7]` …
    ///
    /// Returns `None` for text that does not start with a status word and for
    /// an expression that does not read — both extraction artefacts, which the
    /// validator treats as unknown rather than as an unconditional status.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut it = text.split_whitespace();
        let word = it.next()?;
        let kind = StatusKind::parse_word(word)?;
        let rest: Vec<&str> = it.collect();
        let expr = if rest.is_empty() {
            None
        } else {
            Some(Expr::parse(&rest.join(" ")).ok()?)
        };
        Some(Self { kind, expr })
    }
}

/// A Bedingung expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    /// `[10]`, `[UB1]`, `[1P0..1]`
    Cond(String),
    /// Juxtaposition — `[931] [494]`. Allgemeine Festlegungen 6.1d Kap. 6.4.6:
    /// „Zwischen Formatbedingungen und Voraussetzungen wird kein Operator
    /// genutzt“, and the Formatbedingung applies when the Voraussetzungen
    /// right of it are met. It binds tighter than `∧` (leading formats before a
    /// choice excepted, see [`Expr::parse`]), so the `[901]` of
    /// `[2] ∧ ([3] ∨ [4])[901] ∧ [555]` attaches to the bracketed group.
    Then(Vec<Expr>),
    /// `∧` — all.
    And(Vec<Expr>),
    /// `∨` — at least one.
    Or(Vec<Expr>),
    /// `⊻` — exactly one.
    Xor(Vec<Expr>),
}

/// Why an expression does not read.
///
/// The AHB tables are extracted from a PDF, where a column break can cut an
/// expression in half. Such a fragment parses into a different, valid-looking
/// expression unless it is refused here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprError {
    /// A character that is neither a Bedingung, an operator nor a parenthesis.
    Stray(char),
    /// `[` with no `]`.
    Unterminated,
    /// `[]`.
    EmptyCondition,
    /// An operator with nothing to join, or two operators in a row.
    MissingOperand,
    /// The parentheses do not balance.
    Parentheses,
    /// No expression at all.
    Empty,
}

impl fmt::Display for ExprError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stray(c) => write!(f, "stray character {c:?}"),
            Self::Unterminated => f.write_str("a `[` with no `]`"),
            Self::EmptyCondition => f.write_str("an empty `[]`"),
            Self::MissingOperand => f.write_str("an operator with no operand"),
            Self::Parentheses => f.write_str("unbalanced parentheses"),
            Self::Empty => f.write_str("no expression"),
        }
    }
}

/// Why an expression that reads cannot be evaluated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalError {
    /// `∨` or `⊻` between a Voraussetzung and a Formatbedingung, a
    /// Wiederholbarkeit or a Zeitpunktangabe. Allgemeine Festlegungen 6.1d
    /// Kap. 6.4.6 joins a Formatbedingung to a Voraussetzung by juxtaposition
    /// and a Zeitpunktangabe by `∧`; a choice between the two has no reading.
    ChoiceOverNeutral,
    /// A Paketvoraussetzung that leads back to its own Paket.
    PaketCycle(String),
    /// A Paketvoraussetzung that does not read.
    PaketExpression(String, ExprError),
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChoiceOverNeutral => f.write_str(
                "∨/⊻ between a Voraussetzung and a Formatbedingung, Wiederholbarkeit or Zeitpunktangabe",
            ),
            Self::PaketCycle(p) => write!(f, "the Paketvoraussetzung of [{p}] cites [{p}]"),
            Self::PaketExpression(p, e) => {
                write!(f, "the Paketvoraussetzung of [{p}] does not read: {e}")
            }
        }
    }
}

/// A Paket citation `[kPn..m]` (Allgemeine Festlegungen 6.1d Kap. 6.9.2).
///
/// `k` is the Paketkennzeichen, whose Paketvoraussetzung says whether the
/// Paket applies at all; `n..m` is the Paketmerkmal, the minimal and maximal
/// repetition of the marked Qualifier/Code within the Paket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paket {
    /// The Paketkennzeichen, e.g. `1P`.
    pub id: String,
    /// Minimal repetition of the Qualifier/Code.
    pub min: usize,
    /// Maximal repetition; `None` where the AHB prints `n` for „nicht exakt
    /// angegeben“.
    pub max: Option<usize>,
}

impl Paket {
    /// Read `1P0..1`, `10P1..1`, `2P0..n` — the text between the brackets.
    #[must_use]
    pub fn parse(cited: &str) -> Option<Self> {
        let p = cited.find('P')?;
        let (number, rest) = cited.split_at(p);
        if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let id = format!("{number}P");
        let merkmal = &rest[1..];
        if merkmal.is_empty() {
            return Some(Self {
                id,
                min: 0,
                max: None,
            });
        }
        let (low, high) = merkmal.split_once("..")?;
        Some(Self {
            id,
            min: low.parse().ok()?,
            max: if high == "n" {
                None
            } else {
                Some(high.parse().ok()?)
            },
        })
    }
}

impl Expr {
    /// Parse an expression of bracketed Bedingungen joined by `∧`, `∨`, `⊻`,
    /// by juxtaposition, and grouped by parentheses.
    ///
    /// Juxtaposition binds tighter than the three operators, except after
    /// leading Formatbedingungen: „Folgen nach Formatbedingungen weitere
    /// Voraussetzungen, dann sind die Formatbedingungen immer dann anzuwenden,
    /// wenn die genannten Voraussetzungen erfüllt sind“ (Allgemeine
    /// Festlegungen 6.1d Kap. 6.4.6, S. 61). So `[914] ∧ [937] [127] ⊻ [128]`
    /// is `([914] ∧ [937]) ([127] ⊻ [128])`; attached to `[127]` alone, the
    /// formats would never be checked, because `[128]` states none.
    ///
    /// Mixed operators group left to right. Kap. 6.4.6 (S. 60) states no order
    /// among them and requires parentheses („ist eine Gewichtung durch Nutzung
    /// runder Klammern () vorgegeben“); the published expressions that lack
    /// them where it matters are pinned by a test.
    ///
    /// # Errors
    ///
    /// When the text is not an expression — see [`ExprError`].
    pub fn parse(text: &str) -> Result<Self, ExprError> {
        let toks = lex(text)?;
        if toks.is_empty() {
            return Err(ExprError::Empty);
        }
        let mut pos = 0;
        let e = parse_chain(&toks, &mut pos)?;
        if pos != toks.len() {
            return Err(ExprError::Parentheses);
        }
        Ok(e)
    }

    /// Every Bedingung number the expression cites.
    #[must_use]
    pub fn cited(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    /// Every Paket the expression cites, with its Paketmerkmal.
    #[must_use]
    pub fn pakete(&self) -> Vec<Paket> {
        self.cited()
            .into_iter()
            .filter(|id| ConditionKind::of(id) == ConditionKind::Paket)
            .filter_map(Paket::parse)
            .collect()
    }

    fn collect<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Expr::Cond(c) => out.push(c),
            Expr::Then(v) | Expr::And(v) | Expr::Or(v) | Expr::Xor(v) => {
                for e in v {
                    e.collect(out);
                }
            }
        }
    }

    /// Whether every Bedingung this cites is a Hinweis.
    ///
    /// Allgemeine Festlegungen 6.1d Kap. 6.4.6: the part of a `⊻`/`∨`/`∧`
    /// connection carrying a number between 500 and 899 „stellt … immer nur
    /// einen Hinweis als solchen dar und ist damit nicht Bestandteil der
    /// einzuhaltenden Voraussetzung“.
    fn is_hinweis(&self) -> bool {
        let cited = self.cited();
        !cited.is_empty()
            && cited
                .iter()
                .all(|id| ConditionKind::of(id) == ConditionKind::Hinweis)
    }

    /// Whether this cites anything that gates the place — a Voraussetzung or
    /// a Paket. A Formatbedingung, a Wiederholbarkeit and a Zeitpunktangabe
    /// do not (Kap. 6.4).
    fn gates(&self) -> bool {
        self.cited().iter().any(|id| {
            matches!(
                ConditionKind::of(id),
                ConditionKind::Voraussetzung | ConditionKind::Paket
            )
        })
    }

    /// Evaluate with `oracle` answering each Bedingung.
    ///
    /// `Neutral` is the neutral element of `∧` and of juxtaposition. A `∨` or
    /// `⊻` drops the Hinweis parts and then admits either all-`Neutral`
    /// operands or none.
    ///
    /// # Errors
    ///
    /// When the oracle fails, or the expression joins a Voraussetzung and a
    /// Formatbedingung, Wiederholbarkeit or Zeitpunktangabe by `∨`/`⊻`.
    pub fn eval(
        &self,
        oracle: &mut dyn FnMut(&str) -> Result<Truth, EvalError>,
    ) -> Result<Truth, EvalError> {
        self.eval_recording(&mut Vec::<()>::new(), &mut |id, _| oracle(id))
    }

    /// Keep causes only from branches whose unknown value survives the enclosing operator.
    pub(super) fn eval_recording<T>(
        &self,
        causes: &mut Vec<T>,
        oracle: &mut impl FnMut(&str, &mut Vec<T>) -> Result<Truth, EvalError>,
    ) -> Result<Truth, EvalError> {
        let start = causes.len();
        let result = match self {
            Expr::Cond(c) => oracle(c, causes),
            // Kap. 6.4.6: a Formatbedingung stands before the Voraussetzungen
            // it applies under, and contributes nothing to whether the place
            // is required — the same reading `∧` gives a neutral operand.
            Expr::Then(v) | Expr::And(v) => {
                let mut vals = Vec::with_capacity(v.len());
                for e in v {
                    vals.push(e.eval_recording(causes, oracle)?);
                }
                Ok(if vals.contains(&Truth::False) {
                    Truth::False
                } else if vals.contains(&Truth::Unknown) {
                    Truth::Unknown
                } else if vals.iter().all(|t| *t == Truth::Neutral) {
                    Truth::Neutral
                } else {
                    Truth::True
                })
            }
            Expr::Or(v) => {
                let vals = choice_values(v, causes, oracle)?;
                Ok(if vals.is_empty() {
                    Truth::Neutral
                } else if vals.contains(&Truth::True) {
                    Truth::True
                } else if vals.contains(&Truth::Unknown) {
                    Truth::Unknown
                } else {
                    Truth::False
                })
            }
            // Kap. 6.4.6: „genau nur eine Bedingung bzw. eine geklammerte
            // Aussage … darf erfüllt sein“ — two met operands settle it
            // whatever the rest is.
            Expr::Xor(v) => {
                let vals = choice_values(v, causes, oracle)?;
                if vals.is_empty() {
                    return Ok(Truth::Neutral);
                }
                let trues = vals.iter().filter(|t| **t == Truth::True).count();
                Ok(if trues >= 2 {
                    Truth::False
                } else if vals.contains(&Truth::Unknown) {
                    Truth::Unknown
                } else if trues == 1 {
                    Truth::True
                } else {
                    Truth::False
                })
            }
        };
        if !matches!(result, Ok(Truth::Unknown)) {
            causes.truncate(start);
        }
        result
    }
}

/// The operands of a `∨`/`⊻` that carry a truth value.
///
/// Kap. 6.4.6 drops the Hinweis parts. What is left has to agree on whether
/// it gates the place at all: a choice between a Voraussetzung and a
/// Formatbedingung, a Wiederholbarkeit or a Zeitpunktangabe is not a choice
/// the Allgemeine Festlegungen give a reading — they join a Formatbedingung
/// by juxtaposition and a Zeitpunktangabe by `∧`. An operand that gates
/// nothing and stands among its own kind is the neutral element.
fn choice_values<T>(
    operands: &[Expr],
    causes: &mut Vec<T>,
    oracle: &mut impl FnMut(&str, &mut Vec<T>) -> Result<Truth, EvalError>,
) -> Result<Vec<Truth>, EvalError> {
    let kept: Vec<&Expr> = operands.iter().filter(|e| !e.is_hinweis()).collect();
    let gating = kept.iter().filter(|e| e.gates()).count();
    if gating > 0 && gating < kept.len() {
        return Err(EvalError::ChoiceOverNeutral);
    }
    let mut vals = Vec::with_capacity(kept.len());
    for e in kept {
        let t = e.eval_recording(causes, oracle)?;
        if t != Truth::Neutral {
            vals.push(t);
        }
    }
    Ok(vals)
}

/// Binding strength: a citation, then juxtaposition, then the three operators.
fn precedence(e: &Expr) -> u8 {
    match e {
        Expr::Cond(_) => 3,
        Expr::Then(_) => 2,
        Expr::And(_) | Expr::Or(_) | Expr::Xor(_) => 1,
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn operand(f: &mut fmt::Formatter<'_>, e: &Expr, floor: u8) -> fmt::Result {
            if precedence(e) < floor {
                write!(f, "({e})")
            } else {
                write!(f, "{e}")
            }
        }
        fn join(f: &mut fmt::Formatter<'_>, v: &[Expr], op: &str, floor: u8) -> fmt::Result {
            for (i, e) in v.iter().enumerate() {
                if i > 0 {
                    write!(f, "{op}")?;
                }
                operand(f, e, floor)?;
            }
            Ok(())
        }
        match self {
            Expr::Cond(c) => write!(f, "[{c}]"),
            Expr::Then(v) => join(f, v, " ", 2),
            Expr::And(v) => join(f, v, " ∧ ", 2),
            // A format bundled with one alternative is bracketed there, or it
            // would read as applying to all of them.
            Expr::Or(v) => join(f, v, " ∨ ", 3),
            Expr::Xor(v) => join(f, v, " ⊻ ", 3),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Cond(String),
    And,
    Or,
    Xor,
    Open,
    Close,
}

fn lex(text: &str) -> Result<Vec<Tok>, ExprError> {
    let mut out = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '[' => {
                let start = i + 1;
                while i < chars.len() && chars[i] != ']' {
                    i += 1;
                }
                if i >= chars.len() {
                    return Err(ExprError::Unterminated);
                }
                let id: String = chars[start..i].iter().collect();
                let id = id.trim();
                if id.is_empty() {
                    return Err(ExprError::EmptyCondition);
                }
                if let Some(stray) = id.chars().find(|c| c.is_whitespace() || *c == '[') {
                    return Err(ExprError::Stray(stray));
                }
                out.push(Tok::Cond(id.to_owned()));
                i += 1;
            }
            '∧' => {
                out.push(Tok::And);
                i += 1;
            }
            '∨' => {
                out.push(Tok::Or);
                i += 1;
            }
            '⊻' => {
                out.push(Tok::Xor);
                i += 1;
            }
            '(' => {
                out.push(Tok::Open);
                i += 1;
            }
            ')' => {
                out.push(Tok::Close);
                i += 1;
            }
            c if c.is_whitespace() => i += 1,
            c => return Err(ExprError::Stray(c)),
        }
    }
    Ok(out)
}

fn parse_atom(toks: &[Tok], pos: &mut usize) -> Result<Expr, ExprError> {
    match toks.get(*pos) {
        Some(Tok::Cond(c)) => {
            *pos += 1;
            Ok(Expr::Cond(c.clone()))
        }
        Some(Tok::Open) => {
            *pos += 1;
            let inner = parse_chain(toks, pos)?;
            if toks.get(*pos) != Some(&Tok::Close) {
                return Err(ExprError::Parentheses);
            }
            *pos += 1;
            Ok(inner)
        }
        _ => Err(ExprError::MissingOperand),
    }
}

/// A maximal run of adjacent operands — `[931] [494]`, `([3] ∨ [4])[901]`.
fn parse_juxtaposition(toks: &[Tok], pos: &mut usize) -> Result<Expr, ExprError> {
    let mut items = vec![parse_atom(toks, pos)?];
    while matches!(toks.get(*pos), Some(Tok::Cond(_) | Tok::Open)) {
        items.push(parse_atom(toks, pos)?);
    }
    if items.len() == 1 {
        Ok(items.remove(0))
    } else {
        Ok(Expr::Then(items))
    }
}

fn parse_chain(toks: &[Tok], pos: &mut usize) -> Result<Expr, ExprError> {
    // The first operand that is more than a format, and whether it is
    // bracketed: „Gelten Formatbedingungen nur dann, wenn gewisse
    // Voraussetzungen erfüllt sind, dann stehen die Formatbedingungen vor
    // diesen Voraussetzungen und werden gemeinsam durch die Nutzung runder
    // Klammern gebündelt“ (S. 61), so `([931] [60]) ⊻ [61]` keeps its format
    // on `[60]`.
    let mut bracketed = vec![toks.get(*pos) == Some(&Tok::Open)];
    let mut operands = vec![parse_juxtaposition(toks, pos)?];
    let mut operators = Vec::new();
    while let Some(op) = toks
        .get(*pos)
        .filter(|t| matches!(t, Tok::And | Tok::Or | Tok::Xor))
    {
        *pos += 1;
        operators.push(op.clone());
        bracketed.push(toks.get(*pos) == Some(&Tok::Open));
        operands.push(parse_juxtaposition(toks, pos)?);
    }
    let formats = split_leading_formats(&mut operands, &mut operators, &bracketed);
    let chain = group_left(operands, operators);
    Ok(match formats {
        Some(formats) => Expr::Then(vec![formats, chain]),
        None => chain,
    })
}

/// Take the Formatbedingungen that stand before a run of Voraussetzungen off
/// the chain — `[914] ∧ [937]` of `[914] ∧ [937] [127] ⊻ [128]`.
///
/// Only where a later operand is a choice and none of them brings a format of
/// its own: `[931] [1] ⊻ [932] [2]` pairs each format with its Voraussetzung,
/// and under `∧` alone the two groupings are the same statement.
fn split_leading_formats(
    operands: &mut Vec<Expr>,
    operators: &mut Vec<Tok>,
    bracketed: &[bool],
) -> Option<Expr> {
    fn is_format(e: &Expr) -> bool {
        matches!(e, Expr::Cond(id) if ConditionKind::of(id) == ConditionKind::Format)
    }
    fn cites_format(e: &Expr) -> bool {
        e.cited()
            .iter()
            .any(|id| ConditionKind::of(id) == ConditionKind::Format)
    }
    let first = operands.iter().position(|e| !is_format(e))?;
    let Expr::Then(items) = &operands[first] else {
        return None;
    };
    let own = items.iter().position(|e| !is_format(e))?;
    if own == 0
        || bracketed[first]
        || operators[..first].iter().any(|op| *op != Tok::And)
        || operators[first..].iter().all(|op| *op == Tok::And)
        || items[own..]
            .iter()
            .chain(&operands[first + 1..])
            .any(cites_format)
    {
        return None;
    }
    let mut formats: Vec<Expr> = operands.drain(..first).collect();
    operators.drain(..first);
    if let Expr::Then(items) = &mut operands[0] {
        formats.extend(items.drain(..own));
        if items.len() == 1 {
            operands[0] = items.remove(0);
        }
    }
    Some(if formats.len() == 1 {
        formats.remove(0)
    } else {
        Expr::And(formats)
    })
}

/// Join operands left to right, a run of one operator into one node.
fn group_left(operands: Vec<Expr>, operators: Vec<Tok>) -> Expr {
    let mut operands = operands.into_iter();
    let first = operands.next().expect("a chain has an operand");
    operators
        .into_iter()
        .zip(operands)
        .fold(first, |acc, (op, rhs)| match (op, acc) {
            (Tok::And, Expr::And(mut v)) => {
                v.push(rhs);
                Expr::And(v)
            }
            (Tok::And, a) => Expr::And(vec![a, rhs]),
            (Tok::Or, Expr::Or(mut v)) => {
                v.push(rhs);
                Expr::Or(v)
            }
            (Tok::Or, a) => Expr::Or(vec![a, rhs]),
            (_, Expr::Xor(mut v)) => {
                v.push(rhs);
                Expr::Xor(v)
            }
            (_, a) => Expr::Xor(vec![a, rhs]),
        })
}

/// The value of a Bedingung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
    /// Met.
    True,
    /// Not met.
    False,
    /// Cannot be decided from the message.
    Unknown,
    /// Not a Voraussetzung — a Hinweis, Format, Wiederholbarkeit or
    /// Zeitpunkt condition that never gates presence.
    Neutral,
}

/// What kind of Bedingung a number denotes (Kap. 6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionKind {
    /// `[1]`–`[499]`.
    Voraussetzung,
    /// `[500]`–`[899]`.
    Hinweis,
    /// `[901]`–`[999]`.
    Format,
    /// `[2000]`–`[2499]`.
    Wiederholbarkeit,
    /// `[UB1]`–`[UB3]`.
    Zeitpunkt,
    /// `[nP…]`.
    Paket,
    /// Outside every published range.
    Other,
}

impl ConditionKind {
    /// Classify by number range.
    #[must_use]
    pub fn of(id: &str) -> Self {
        if id.starts_with("UB") {
            return Self::Zeitpunkt;
        }
        if id.contains('P') {
            return Self::Paket;
        }
        match id.parse::<u32>() {
            Ok(1..=499) => Self::Voraussetzung,
            Ok(500..=899) => Self::Hinweis,
            Ok(900..=999) => Self::Format,
            Ok(2000..=2499) => Self::Wiederholbarkeit,
            _ => Self::Other,
        }
    }
}

/// A pattern of one segment as the Bedingungen cite it: `STS+7++xxx+ZW4`,
/// `CCI+Z61++ZF9`, `BGM+E03`, `DTM+471`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentPattern {
    /// The segment tag.
    pub tag: String,
    /// Per element, per component: the admitted values, or `None` for any.
    pub elements: Vec<Vec<Option<Vec<String>>>>,
}

impl SegmentPattern {
    /// Parse `TAG+e1+e2…`; `xxx` and an empty element match anything, `A/B`
    /// lists alternatives, `?+` and `?:` are release-escaped separators.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim_end_matches([',', '.', ';', ')']);
        let (tag, rest) = match text.find('+') {
            Some(i) => (&text[..i], &text[i + 1..]),
            None => (text, ""),
        };
        if tag.len() != 3 || !tag.chars().all(|c| c.is_ascii_uppercase()) {
            return None;
        }
        let elements = split_unescaped(rest, '+')
            .into_iter()
            .map(|el| {
                split_unescaped(&el, ':')
                    .into_iter()
                    .map(|comp| {
                        let comp = comp.replace("?+", "+").replace("?:", ":");
                        if comp.is_empty()
                            || comp.eq_ignore_ascii_case("xxx")
                            || comp.eq_ignore_ascii_case("xxxx")
                        {
                            None
                        } else {
                            Some(comp.split('/').map(str::to_owned).collect())
                        }
                    })
                    .collect()
            })
            .collect();
        Some(Self {
            tag: tag.to_owned(),
            elements,
        })
    }

    /// Whether `seg` matches this pattern.
    #[must_use]
    pub fn matches(&self, seg: &edifact::Segment<'_>) -> bool {
        seg.tag == self.tag && self.matches_components(|ei, ci| seg.component_str(ei, ci))
    }

    pub(super) fn matches_components<'a>(
        &self,
        component: impl Fn(usize, usize) -> Option<&'a str>,
    ) -> bool {
        self.elements.iter().enumerate().all(|(ei, comps)| {
            comps
                .iter()
                .enumerate()
                .all(|(ci, alternatives)| match alternatives {
                    None => true,
                    Some(alts) => {
                        component(ei, ci).is_some_and(|v| alts.iter().any(|a| code_matches(a, v)))
                    }
                })
        })
    }
}

impl SegmentPattern {
    /// This pattern with each code placed in the data element the MIG lists it
    /// under, among the `layouts` of its tag.
    ///
    /// A Bedingung writes the codes of a segment positionally, and the AHBs
    /// drop an element they leave empty: ORDERS AHB 1.1b writes „Wenn IMD+Z01
    /// vorhanden" for the Abonnement the MIG 1.4c (S. 20) puts in DE 7081 —
    /// `IMD++Z01`, the second element, with DE 7077 „Nicht benutzt". Read by
    /// position, the pattern asks DE 7077 for a code it never carries, and the
    /// place the Bedingung gates is never owed.
    ///
    /// A code stays where it is written when some layout of the tag admits it
    /// there, or leaves that place a free value. It moves only when the
    /// layouts admit every alternative at exactly one other place the pattern
    /// leaves open — so no reading the MIG supports is changed, and an
    /// ambiguous one is left as written.
    #[must_use]
    pub fn anchored(&self, layouts: &[super::model::SegmentNode]) -> Self {
        let tagged: Vec<&super::model::SegmentNode> =
            layouts.iter().filter(|l| l.tag == self.tag).collect();
        if tagged.is_empty() {
            return self.clone();
        }
        let leaf = |l: &super::model::SegmentNode, ei: usize, ci: usize| {
            l.leaves()
                .find(|&(e, c, _)| e == ei && c == ci)
                .map(|(_, _, el)| el.clone())
        };
        let fits = |p: &SegmentPattern| {
            p.elements.iter().enumerate().all(|(ei, comps)| {
                comps.iter().enumerate().all(|(ci, alternatives)| {
                    let Some(alts) = alternatives else {
                        return true;
                    };
                    tagged.iter().any(|l| match leaf(l, ei, ci) {
                        Some(el) => {
                            el.status != "N"
                                && (el.codes.is_empty()
                                    || alts
                                        .iter()
                                        .all(|a| el.codes.iter().any(|c| code_matches(a, &c.code))))
                        }
                        None => false,
                    })
                })
            })
        };
        if fits(self) {
            return self.clone();
        }
        // The AHB drops an element it leaves empty: „STS+E01+ZG2" is the
        // `STS+E01++ZG2` the MIG lays out, „IMD+Z36+Z13" the `IMD++Z36+Z13`.
        // The first single gap that seats every code where the MIG admits it
        // is the reading.
        for k in 0..=self.elements.len() {
            let mut gapped = self.clone();
            gapped.elements.insert(k, Vec::new());
            if fits(&gapped) {
                return gapped;
            }
        }
        let mut out = self.clone();
        for (ei, comps) in self.elements.iter().enumerate() {
            for (ci, alternatives) in comps.iter().enumerate() {
                let Some(alts) = alternatives else { continue };
                let fits_here = tagged.iter().any(|l| match leaf(l, ei, ci) {
                    Some(el) => {
                        (el.codes.is_empty() && el.status != "N")
                            || alts
                                .iter()
                                .all(|a| el.codes.iter().any(|c| code_matches(a, &c.code)))
                    }
                    None => false,
                });
                if fits_here {
                    continue;
                }
                let mut places: Vec<(usize, usize)> = tagged
                    .iter()
                    .flat_map(|l| l.leaves())
                    .filter(|(_, _, el)| {
                        el.status != "N"
                            && alts
                                .iter()
                                .all(|a| el.codes.iter().any(|c| code_matches(a, &c.code)))
                    })
                    .map(|(e, c, _)| (e, c))
                    .collect();
                places.sort_unstable();
                places.dedup();
                let [(te, tc)] = places[..] else { continue };
                let open = out
                    .elements
                    .get(te)
                    .and_then(|cs| cs.get(tc))
                    .is_none_or(Option::is_none);
                if !open {
                    continue;
                }
                out.elements[ei][ci] = None;
                if out.elements.len() <= te {
                    out.elements.resize(te + 1, Vec::new());
                }
                if out.elements[te].len() <= tc {
                    out.elements[te].resize(tc + 1, None);
                }
                out.elements[te][tc] = Some(alts.clone());
            }
        }
        out
    }
}

/// A pattern value against a wire value: a lowercase letter in the pattern
/// stands for any one character (`1-b:1.9.e` names a family of OBIS-Kennzahlen).
fn code_matches(pattern: &str, value: &str) -> bool {
    if pattern == value {
        return true;
    }
    if !pattern.chars().any(|c| c.is_ascii_lowercase()) {
        return false;
    }
    let (p, v): (Vec<char>, Vec<char>) = (pattern.chars().collect(), value.chars().collect());
    p.len() == v.len()
        && p.iter()
            .zip(&v)
            .all(|(pc, vc)| pc.is_ascii_lowercase() || pc == vc)
}

fn split_unescaped(s: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '?'
            && let Some(&n) = chars.peek()
        {
            cur.push('?');
            cur.push(n);
            chars.next();
            continue;
        }
        if c == sep {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    if s.is_empty() {
        out.clear();
    }
    out
}

/// Where a cited segment is looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// The whole message.
    Message,
    /// The nearest enclosing occurrence of the named group, else the message.
    Group(String),
}

/// A Wiederholbarkeit that ties how often a place occurs to how many of *some
/// other* segment the Vorgang carries.
///
/// „Für jede Messlokations-ID im SG5 LOC+Z17 (Messlokation) DE3225 genau einmal
/// anzugeben" (`\[2284\]`) does not make its `Muss` unconditional: it makes it one
/// occurrence **per** `LOC+Z17`. A Vorgang naming no Messlokation owes none,
/// and reporting the group missing there rejects a conformant message.
///
/// The distinction matters because the counted segment is often optional:
/// `LOC+Z17` on a Lieferbeginn, `SEQ+Z79` on an answer. Where the text counts
/// something that always exists — „genau einmal je SG4 IDE (Vorgang)" — this
/// parses to `None` and the status stays unconditionally required, which is
/// what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProSegment {
    /// The segment each occurrence is owed for.
    pub pattern: SegmentPattern,
}

impl ProSegment {
    /// Parse a „für jede … `SG<n> TAG+code`" Wiederholbarkeit.
    ///
    /// Returns `None` when the text states no per-segment multiplicity, or
    /// when what it counts is the Vorgang itself.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let lower = text.to_lowercase();
        // „so oft zu wiederholen, wie …" counts by a criterion rather than by
        // a segment („wie Tranchen zu der Marktlokation vorhanden sind"), so
        // it is deliberately not in this list: the thing counted is not on the
        // wire of this message.
        let per_each = [
            "für jede",
            "für jeden",
            "für jedes",
            "je sg",
            "einmal für jede",
        ]
        .iter()
        .any(|m| lower.contains(m));
        if !per_each {
            return None;
        }
        let pattern = first_group_segment(text)?;
        // `IDE` is the Vorgang. „genau einmal je SG4 IDE" is a multiplicity of
        // one per Vorgang, and a Vorgang is always there.
        if pattern.tag == "IDE" {
            return None;
        }
        Some(Self { pattern })
    }
}

/// The first `SG<n> TAG+code…` a Bedingung text names.
fn first_group_segment(text: &str) -> Option<SegmentPattern> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i + 3 < chars.len() {
        // `SG` followed by digits, whitespace, then a three-letter tag.
        if chars[i] == 'S' && chars[i + 1] == 'G' && chars[i + 2].is_ascii_digit() {
            let mut j = i + 2;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let start = j;
            while j < chars.len() && !chars[j].is_whitespace() && chars[j] != '(' && chars[j] != ','
            {
                j += 1;
            }
            let token: String = chars[start..j].iter().collect();
            if let Some(p) = SegmentPattern::parse(&token) {
                return Some(p);
            }
            // A bare tag with no `+code` still names the segment.
            if token.len() == 3 && token.chars().all(|c| c.is_ascii_uppercase()) {
                return Some(SegmentPattern {
                    tag: token,
                    elements: Vec::new(),
                });
            }
            i = j;
            continue;
        }
        i += 1;
    }
    None
}

/// The RFF family whose SG6 occurrences supply the cited DE1156 ordinal.
pub(super) fn period_number(
    message: &str,
    rule: &super::model::ElementRule,
    qualifier: &str,
) -> Option<(&'static str, &'static [&'static str])> {
    let (id, family): (_, &[_]) = match (message, qualifier) {
        ("UTILTS", "Z49" | "Z53") => ("55", &["Z49", "Z53"]),
        ("UTILMD", "Z49" | "Z53") => ("126", &["Z49", "Z53"]),
        ("UTILMD", "Z48" | "Z55") => ("127", &["Z48", "Z55"]),
        ("UTILMD", "Z47" | "Z54") => ("128", &["Z47", "Z54"]),
        _ => return None,
    };
    (rule.de == "1156"
        && rule.operands.iter().any(|op| {
            Status::parse(&op.operand)
                .and_then(|s| s.expr)
                .is_some_and(|expr| expr.cited().contains(&id))
        }))
    .then_some((id, family))
}

/// The DTM+Z25 constraint selected by the SG6 period reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodStart {
    /// Period 1 starts at or before the midnight following the message date.
    ByNextMidnight,
    /// Period 1 starts at the midnight following the message date.
    AtNextMidnight,
    /// The start equals the preceding period's end in this reference family.
    PreviousEnd(&'static [&'static str]),
}

/// A PRICAT interval is identified by the article in its own SG36.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceRange {
    /// A six-part transport article.
    PositionalArticle,
    /// The first price zone.
    FirstZone,
    /// A subsequent price zone.
    LaterZone,
    /// A technology article with a quantity-dependent price.
    VariablePrice,
    /// Another line carries the next tier of the same article.
    NextTier,
    /// The lower technology tier boundary matches the linked upper boundary.
    TechnologyBoundary,
    /// A subsequent price zone starts at a related zone’s upper bound.
    ZoneBoundary,
}

impl PriceRange {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "Wenn in dieser SG36 Wert von LIN DE7140 im Format n1-n2-n1-n8-n2-n1" => {
                Some(Self::PositionalArticle)
            }
            "Wenn die zugehörige Artikel-ID in der letzten Stelle eine 1 ist" => {
                Some(Self::FirstZone)
            }
            "Wenn die zugehörige Artikel-ID in der letzten Stelle > 1 ist" => {
                Some(Self::LaterZone)
            }
            "wenn in dieser SG36 der Teil des Codes in LIN DE7140 nach dem \"-\" von \"01\" abweicht" => {
                Some(Self::VariablePrice)
            }
            "wenn in dieser SG17 ein weiteres LIN vorhanden ist, in dem der Teil des Codes vor dem \"-\" des DE7140 mit dem des DE7140 des LIN dieser SG36 identisch ist und in dem der Wert nach dem \"-\" um eins größer ist, als der Wert nach dem \"-\" im DE7140 des LIN dieser SG36" => {
                Some(Self::NextTier)
            }
            "wenn im DE7140 des LIN dieser SG36 der Teil des Codes nach dem \"-\" den Wert 02 hat, muss dieses DE = 0 sein und in allen anderen RNG zu Artikel-ID, bei denen der Teil des Codes vor dem \"-\" mit dem DE7140 des LIN dieser SG36 übereinstimmt, muss der Wert dieses DE mit dem Wert des DE6152 eines anderen RNG zu einer Artikel-ID bei dem der Teil des Codes vor dem \"-\" mit dem DE7140 des LIN dieser SG36 übereinstimmt, identisch sein" => {
                Some(Self::TechnologyBoundary)
            }
            "Wenn in dieser SG36 die letzte Ziffer von LIN DE7140 >1 ist, dann muss es eine SG36 geben dessen Inhalt von LIN DE7140 sich von dem in dieser SG36 nur in der letzten Ziffer unterscheidet und in der der Wert von RNG DE6152 mit dem Wert dieses DE6162 übereinstimmt" => {
                Some(Self::ZoneBoundary)
            }
            _ => None,
        }
    }
}

/// Operator families sharing a UTILTS Rechenschrittidentifikator and Zeitraum-ID.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum FormulaOperators {
    /// Addition and subtraction can share a step.
    Sum,
    /// Positivwert is the only operand of the step.
    Positive,
    /// One divisor and one dividend share the step.
    Division,
    /// Every operand is a factor.
    Product,
}

impl FormulaOperators {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "Wenn in SG8 SEQ+Z37 SG9 CCI+++Z86 CAV+Z69/Z70 (Addition / Subtraktion) vorhanden, darf es in dem Vorgang beliebig viele weitere SG8 SEQ+Z37 mit identischem Rechenschrittidentifikator mit derselben Zeitraum-ID geben, die jedoch ausschließlich die Operatoren Z69/Z70 enthalten dürfen" => {
                Some(Self::Sum)
            }
            "Wenn in SG8 SEQ+Z37 SG9 CCI+++Z86 CAV+Z83 (Positivwert) vorhanden, darf es in dem Vorgang keine weitere SG8 SEQ+Z37 mit identischem Rechenschrittidentifikator und derselben Zeitraum-ID geben" => {
                Some(Self::Positive)
            }
            "Wenn in SG8 SEQ+Z37 SG9 CCI+++Z86 CAV+Z80/Z81 (Divisor / Dividend) vorhanden, muss in diesem Vorgang genau eine zweite SG8 SEQ+Z37 mit identischen Rechenschrittidentifikator und derselben Zeitraum-ID vorhanden sein, sodass das eine SG8 SEQ+Z37 den Operator Z80 (Divisor) und das andere SG8 SEQ+Z37 den Operator Z81 (Dividend) enthält" => {
                Some(Self::Division)
            }
            "Wenn in SG8 SEQ+Z37 SG9 CCI+++Z86 CAV+Z82 (Faktor) vorhanden, darf es in dem Vorgang beliebig viele weitere SG8 SEQ+Z37 mit identischem Rechenschrittidentifikator und derselben Zeitraum-ID geben, die jedoch ausschließlich CAV+Z82 enthalten" => {
                Some(Self::Product)
            }
            _ => None,
        }
    }

    pub(super) fn from_code(code: &str) -> Option<Self> {
        match code {
            "Z69" | "Z70" => Some(Self::Sum),
            "Z83" => Some(Self::Positive),
            "Z80" | "Z81" => Some(Self::Division),
            "Z82" => Some(Self::Product),
            _ => None,
        }
    }
}

impl PeriodStart {
    fn parse(text: &str) -> Option<Self> {
        let clause = text.strip_prefix("Wenn dieses DTM+Z25 (Verwendung der Daten ab) ")?;
        let (head, consequence) = clause.split_once(", muss das Datum ")?;
        if head.starts_with("im SG6 RFF (Verwendungszeitraum der Daten) ") {
            return match (head.split_once(") ")?.1, consequence) {
                (
                    "mit der Zeitraum ID \"1\" im DE1156 ist",
                    "der darauffolgende oder ein älterer Tag 0:00 Uhr deutscher Zeit vom DTM+137 DE2380 (Nachrichtendatum) entsprechen",
                )
                | (
                    "mit der Zeitraum ID \"1\" im DE1156 gekennzeichnet ist",
                    "in diesem DE2380 der direkt auf DTM+137 DE2380 (Nachrichtendatum) folgende Tag 0:00 Uhr oder ein älterer Tag als dieser 0:00 Uhr deutscher Zeit sein",
                ) => Some(Self::ByNextMidnight),
                (
                    "mit der Zeitraum ID \"1\" im DE1156 gekennzeichnet ist",
                    "in diesem DE2380 der direkt auf DTM+137 DE2380 (Nachrichtendatum) folgende Tag 0:00 Uhr deutscher Zeit sein",
                ) => Some(Self::AtNextMidnight),
                _ => None,
            };
        }
        let reference = head
            .strip_prefix("nicht im SG6 ")?
            .strip_suffix(" mit der Zeitraum ID \"1\" im DE1156 ist")?;
        let preceding = consequence
            .strip_prefix("dem DTM+Z26 (Verwendung der Daten bis) des SG6 ")?
            .strip_suffix(" mit der nächst niedrigeren Zeitraum ID im DE1156 entsprechen")?;
        if reference != preceding {
            return None;
        }
        let qualifiers: &[_] = match reference.replace("/ ", "/").as_str() {
            "RFF+Z49/Z53 (Verwendungszeitraum der Daten: Gültige Daten/Keine Daten)" => {
                &["Z49", "Z53"]
            }
            "RFF+Z48/Z55 (Verwendungszeitraum der Daten: Erwartete Daten/Keine Daten erwartet)" => {
                &["Z48", "Z55"]
            }
            "RFF+Z47/Z54 (Verwendungszeitraum der Daten: Im System vorhandene Daten/Im System keine Daten vorhanden)" => {
                &["Z47", "Z54"]
            }
            _ => return None,
        };
        Some(Self::PreviousEnd(qualifiers))
    }
}

/// A receiver-checkable Voraussetzung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Voraussetzung {
    /// UTILTS condition `[15]` counts steps referencing a Messlokation in the transaction and period.
    SingleMeteringStep,
    /// A step selects its own operator and the operands with the same keys.
    FormulaOperators(FormulaOperators),
    /// A price interval selected by its own line article.
    PriceRange(PriceRange),
    /// A time constraint applies to the selected first or subsequent SG6.
    PeriodStart(PeriodStart),
    /// PRICAT `[43]` and `[47]` require both a Z32 price sheet and the stated LIN DE7140 shape.
    Z32ArticleShape {
        /// Modern four-group Artikel-ID, or a historic thirteen-digit Artikelnummer.
        modern: bool,
    },
    /// Another SG8 identifies the same bundle object under the specified keys.
    MatchingBundleObject {
        /// Permitted SEQ DE1229 codes, identical on both occurrences.
        codes: &'static [&'static str],
        /// Compare SEQ DE1050.
        same_period: bool,
        /// Compare RFF+Z33 DE1156.
        same_position: bool,
    },
    /// Two distinct SG8 Z45 occurrences in one period carry the specified article pair.
    PeriodArticlePair {
        /// The article in the first occurrence.
        first: &'static str,
        /// One of the permitted counterparts in a different occurrence.
        counterparts: &'static [&'static str],
    },
    /// The product and property select a row requiring Wertedetails in the configuration list.
    ProductValueRequired,
    /// A named column in a release-bound list, read for the current segment.
    InCodeList(super::CodeListColumn),
    /// UTILMD `[403]` and `[404]` compare a message party with the MSB assigned within a Vorgang.
    AssignedMsbDiffers {
        /// The NAD party, SEQ scope, CCI characteristic and CAV value named by the rule.
        path: Box<[SegmentPattern; 4]>,
    },
    /// „Wenn SG4 STS+7++xxx+ZAP vorhanden" / „… nicht vorhanden", and the
    /// **path** the AHBs write when the place sits inside another: „Wenn in
    /// dieser SG8 SEQ+Z01 SG10 CCI+++ZA6 … CAV+E02 (SLP/SEP) vorhanden".
    ///
    /// A path is satisfied when each pattern is found after the one before it,
    /// inside the scope. That is deliberately looser than „nested": the
    /// structure would let a `CAV` of the *next* `SG10` answer for this one,
    /// and reading it strictly would refuse messages the AHB admits. Kap. 6.5
    /// leaves what cannot be read undecided; this can be read, and the reading
    /// errs towards satisfying rather than refusing.
    Present {
        /// Where to look.
        scope: Scope,
        /// What to look for: outermost first for a path, or the alternatives.
        patterns: Vec<SegmentPattern>,
        /// „oder" between them — any one satisfies it. „wenn SG3
        /// `AJT+Z58+S_0109` oder SG3 `AJT+Z59+S_0109` oder SG3
        /// `AJT+Z60+S_0109` vorhanden" is three Antwortcodes of which one is
        /// sent, and reading it as a path would demand all three and fire the
        /// rule almost never.
        alternatives: bool,
        /// „nicht vorhanden“.
        negate: bool,
    },
    /// „Wenn SG10 QTY DE6063 mit Wert 220 vorhanden" — or, with `suffix`,
    /// „… DE7140 bei der die letzten beiden Stellen mit dem Wert "01" …".
    ///
    /// Also the two shapes the AHBs write far more often than „mit Wert":
    /// „Wenn im DE3155 in demselben COM der Code TE / FX / AJ / AL vorhanden
    /// ist" and „Wenn in dieser SG16 in QTY in DE6411 KWH/K3 vorhanden". Both
    /// list **alternatives**, so the element satisfies the Voraussetzung when it
    /// carries any one of them.
    ElementValue {
        /// Where to look.
        scope: Scope,
        /// The named segment and any qualifier that selects it.
        pattern: SegmentPattern,
        /// The data element number.
        de: String,
        /// The values it may carry — any one satisfies the Voraussetzung.
        values: Vec<String>,
        /// „nicht vorhanden“.
        negate: bool,
        /// Compare the last two characters only.
        suffix: bool,
    },
    /// „Wenn in LOC+172 DE3225 (Meldepunkt) die ID einer Marktlokation
    /// angegeben ist" / „Wenn Wert in SG6 LOC+172 DE3225 genau 11 Stellen".
    ///
    /// The Meldepunkt is polymorphic — DE 3225 carries a Marktlokations-ID, a
    /// Zählpunktbezeichnung, a Netzlokations-ID or an SR-ID, and the AHB gates
    /// places on **which** of them is there. The question is the value's
    /// shape, so [`super::formatbedingung`] answers it and this variant only
    /// says where to look.
    ///
    /// Unlike [`Voraussetzung::ElementValue`] this matches the whole segment
    /// pattern: „in LOC+172" is about the Meldepunkt and not about the
    /// `LOC+Z16` two places away.
    ElementShape {
        /// Where to look.
        scope: Scope,
        /// Which segment — qualifier included.
        pattern: SegmentPattern,
        /// The data element number.
        de: String,
        /// What the value has to look like.
        shape: ValueShape,
        /// „nicht".
        negate: bool,
    },
    /// „Wenn SG8 SEQ+ZH0 mehr als einmal vorhanden".
    Count {
        /// Where to count.
        scope: Scope,
        /// What to count.
        pattern: SegmentPattern,
        /// The count must exceed this.
        more_than: usize,
    },
    /// „Wenn MP-ID in SG2 NAD+MS mit Rolle MSB nicht vorhanden", „Wenn MP-ID in
    /// SG2 NAD+MR (Nachrichtenempfänger) in der Rolle LF/MSB" — the Marktrolle
    /// the sender's or receiver's MP-ID holds. The message does not carry it, so
    /// it is decided from the caller's [`PartnerContext`] and stays unknown where
    /// the caller does not know the role.
    Partner {
        /// Whose MP-ID: `NAD+MS` or `NAD+MR`.
        partei: Partei,
        /// The roles named, any of which satisfies the Bedingung.
        rollen: Vec<String>,
        /// Sector named by the condition.
        sector: Option<Sparte>,
        /// „nicht vorhanden" / „nicht in der Rolle".
        negate: bool,
    },
}

/// The party a role Bedingung speaks of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Partei {
    /// `NAD+MS` — the Nachrichtenabsender.
    Absender,
    /// `NAD+MR` — the Nachrichtenempfänger.
    Empfaenger,
}

/// The two sectors distinguished by EDI@Energy market-party conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sparte {
    /// Electricity.
    Strom,
    /// Gas.
    Gas,
}

/// Independently known facts about one MP-ID.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartyFacts {
    /// Market role in AHB spelling, e.g. `MSB`.
    pub role: Option<String>,
    /// Sector of this MP-ID.
    pub sector: Option<Sparte>,
}

/// Capacity in which the sender offers this Strom metering service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MsbCapacity {
    /// Grundzuständiger Messstellenbetreiber.
    Grundzustaendig,
    /// Wettbewerblicher Messstellenbetreiber.
    Wettbewerblich,
}

/// Facts about the MP-IDs in the message's NAD+MS and NAD+MR.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartnerContext {
    /// NAD+MS.
    pub sender: PartyFacts,
    /// NAD+MR.
    pub receiver: PartyFacts,
    /// Document-specific capacity when separately established for the sender.
    pub sender_msb_capacity: Option<MsbCapacity>,
}

impl PartnerContext {
    /// Build a context when only the market roles are known.
    #[must_use]
    pub fn from_roles(sender: Option<String>, receiver: Option<String>) -> Self {
        Self {
            sender: PartyFacts {
                role: sender,
                sector: None,
            },
            receiver: PartyFacts {
                role: receiver,
                sector: None,
            },
            sender_msb_capacity: None,
        }
    }

    pub(super) fn party(&self, party: Partei) -> &PartyFacts {
        match party {
            Partei::Absender => &self.sender,
            Partei::Empfaenger => &self.receiver,
        }
    }
}

impl PartyFacts {
    /// Three-valued conjunction: either known mismatch rules out the combination.
    pub(super) fn matches(&self, roles: &[String], sector: Option<Sparte>) -> Option<bool> {
        let role_matches = if roles.is_empty() {
            Some(true)
        } else {
            self.role
                .as_deref()
                .map(|role| roles.contains(&normalise_rolle(role)))
        };
        let sector_matches = match sector {
            None => Some(true),
            Some(expected) => self.sector.map(|actual| actual == expected),
        };
        match (role_matches, sector_matches) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        }
    }
}

/// `UENB`/`UNB` → `ÜNB`, everything else upper-cased.
fn normalise_rolle(r: &str) -> String {
    match r.trim().to_uppercase().as_str() {
        "UENB" | "UNB" => "ÜNB".to_owned(),
        other => other.to_owned(),
    }
}

/// Parse the entire party clause so a trailing qualification cannot disappear.
fn parse_partner(text: &str) -> Option<Voraussetzung> {
    let (when, clause) = text.trim_end_matches('.').split_once(' ')?;
    if !when.eq_ignore_ascii_case("wenn") {
        return None;
    }
    let clause = clause.strip_prefix("MP-ID in ")?;
    let (first, rest) = clause.split_once(' ')?;
    let (nad, rest) = if let Some(group) = first.strip_prefix("SG") {
        group.parse::<u16>().ok()?;
        rest.split_once(' ')?
    } else {
        (first, rest)
    };
    let (partei, predicate) = match nad {
        "NAD+MS" => (
            Partei::Absender,
            rest.strip_prefix("(Nachrichtenabsender) ")
                .or_else(|| rest.strip_prefix("(Nachrichtensender) "))
                .unwrap_or(rest),
        ),
        "NAD+MR" => (
            Partei::Empfaenger,
            rest.strip_prefix("(Nachrichtenempfänger) ").unwrap_or(rest),
        ),
        _ => return None,
    };
    let (role_list, sector, negate) = match predicate {
        "aus Sparte Strom" => (None, Some(Sparte::Strom), false),
        "aus Sparte Gas" => (None, Some(Sparte::Gas), false),
        "mit Rolle MSB in der Sparte Gas nicht vorhanden" => (Some("MSB"), Some(Sparte::Gas), true),
        _ => {
            if let Some(roles) = predicate.strip_prefix("mit Rolle ") {
                if let Some(roles) = roles.strip_suffix(" nicht vorhanden") {
                    (Some(roles), None, true)
                } else {
                    (Some(roles.strip_suffix(" vorhanden")?), None, false)
                }
            } else if let Some(roles) = predicate.strip_prefix("nicht in der Rolle ") {
                (Some(roles), None, true)
            } else {
                (Some(predicate.strip_prefix("in der Rolle ")?), None, false)
            }
        }
    };
    let mut rollen = Vec::new();
    if let Some(list) = role_list {
        for role in list.split(" oder ").flat_map(|part| part.split('/')) {
            if role.is_empty() || !role.chars().all(char::is_uppercase) {
                return None;
            }
            rollen.push(normalise_rolle(role));
        }
    }
    Some(Voraussetzung::Partner {
        partei,
        rollen,
        sector,
        negate,
    })
}

/// Re-join an EDIFACT pattern the AHB printed across a line break: a space
/// right after `+`, `-`, `:` or `/` inside a token that looks like `TAG+…` is
/// removed (`PIA+5+1- 1?:1.9.0` → `PIA+5+1-1?:1.9.0`).
///
/// `/` separates the alternatives of one code list (`SEQ+Z04/ ZF7`), and the
/// AHBs set a space after it for readability. Left in, the alternatives after
/// the space are read as prose and the Voraussetzung matches only the first.
fn join_wrapped_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut in_pattern = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '+' && i >= 3 && chars[i - 3..i].iter().all(char::is_ascii_uppercase) {
            in_pattern = true;
        }
        if c == ' ' && in_pattern {
            let prev = out.chars().last();
            let next = chars.get(i + 1).copied();
            if matches!(prev, Some('+' | '-' | ':' | '/'))
                && next.is_some_and(|n| n.is_ascii_alphanumeric() || n == '?')
            {
                i += 1;
                continue;
            }
            // „A14 /A15": the column wrapped before an alternative's slash.
            if prev.is_some_and(|p| p.is_ascii_alphanumeric()) && next == Some('/') {
                i += 1;
                continue;
            }
            // „E_05 48": an EBD number the column broke inside its four
            // digits — rejoined only when the halves make exactly four.
            let token: String = out
                .chars()
                .rev()
                .take_while(|c| !matches!(c, '+' | ':' | '/' | ' '))
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            if let Some(head) = token.strip_prefix("E_")
                && !head.is_empty()
                && head.chars().all(|c| c.is_ascii_digit())
            {
                let tail = chars[i + 1..]
                    .iter()
                    .take_while(|c| c.is_ascii_digit())
                    .count();
                if tail > 0 && head.len() + tail == 4 {
                    i += 1;
                    continue;
                }
            }
            in_pattern = false;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Whether a Bedingung's text is a precondition — „Wenn …" — as opposed to a
/// constraint on what the place carries once it is there.
#[must_use]
pub fn is_precondition(text: &str) -> bool {
    let t = text.trim_start().to_lowercase();
    t.starts_with("wenn ") || t.starts_with("falls ") || t.starts_with("sofern ")
}

/// `SG9` — or the AHB's `S9` — as a group name.
fn group_name(word: &str) -> Option<String> {
    let n = word.strip_prefix("SG").or_else(|| word.strip_prefix('S'))?;
    (!n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).then(|| format!("SG{n}"))
}

/// The group a demonstrative points at — „in dieser SG8", „im selben SG12".
fn named_scope(words: &[&str]) -> Option<String> {
    words
        .windows(2)
        .filter(|w| {
            matches!(
                w[0],
                "dieser" | "diesem" | "diese" | "derselben" | "demselben" | "dieselbe" | "selben"
            )
        })
        .find_map(|w| group_name(w[1].trim_end_matches([',', '.', ';'])))
}

/// Whether a word names a qualified segment — `NAD+MS`, `PIA+5`,
/// `CCI+Z30++Z07`: three uppercase letters and at least one qualifier.
fn names_qualified_segment(word: &str) -> bool {
    let word = word.trim_end_matches([',', '.', ';', ')']);
    let Some((tag, rest)) = word.split_once('+') else {
        return false;
    };
    !rest.is_empty() && tag.len() == 3 && tag.chars().all(|c| c.is_ascii_uppercase())
}

/// Every qualified segment the clause names, and how they combine.
///
/// Several in one clause are either a **path** — „in dieser SG8 SEQ+Z01 SG10
/// `CCI+++ZA6` … `CAV+E02` vorhanden", the place named by where it sits — or
/// **alternatives**, which the AHB joins with „oder".
fn segment_chain(words: &[&str], ti: usize) -> Option<(Vec<SegmentPattern>, bool)> {
    let trimmed = |i: usize| words[i].trim_end_matches([',', '.', ';', ')']);
    let mut at: Vec<usize> = std::iter::once(ti)
        .chain((ti + 1..words.len()).filter(|&i| names_qualified_segment(trimmed(i))))
        .collect();
    // A qualified segment a demonstrative introduces names **where to look**,
    // not a link in the chain, and it does not follow the word order of the
    // wire: „Wenn das SG8 RFF+Z19 … in derselben SG8 SEQ+Z37 nicht vorhanden"
    // asks about the `RFF` inside the `SEQ+Z37`, while naming the `SEQ`
    // second. Read as a chain in printed order that is the structure upside
    // down. The group is already the scope, so the pattern is dropped —
    // unless it is the only one there is.
    if at.len() > 1 {
        let scoped: Vec<usize> = at
            .iter()
            .copied()
            .filter(|&i| !introduced_by_demonstrative(words, i))
            .collect();
        if !scoped.is_empty() {
            at = scoped;
        }
    }
    let patterns: Vec<SegmentPattern> = at
        .iter()
        .flat_map(|&i| split_path(trimmed(i)))
        .map(SegmentPattern::parse)
        .collect::<Option<_>>()?;
    // „oder" standing between two of them makes them alternatives; one inside
    // a parenthetical („Gültige Daten oder keine Daten") does not.
    let alternatives = at.windows(2).any(|w| {
        words[w[0] + 1..w[1]]
            .iter()
            .any(|x| x.eq_ignore_ascii_case("oder"))
    });
    Some((patterns, alternatives))
}

/// Split a word where `/` separates a **path** rather than alternatives.
///
/// „CCI+Z66/CAV+ZH9" is a `CAV+ZH9` inside a `CCI+Z66`, not a `CCI` whose
/// first element takes either code: a `/` followed by another three-letter tag
/// and a `+` is a step down, and `SegmentPattern::parse` reading it as a code
/// list produces a pattern nothing on the wire matches. „SEQ+Z04/ ZF7" is the
/// other case and stays one pattern, because `ZF7` is not a tag.
fn split_path(word: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = word;
    while let Some(i) = rest.find('/') {
        let next = &rest[i + 1..];
        let is_tag = next.len() > 3
            && next.as_bytes()[..3].iter().all(u8::is_ascii_uppercase)
            && next.as_bytes()[3] == b'+';
        if !is_tag {
            break;
        }
        out.push(&rest[..i]);
        rest = next;
    }
    out.push(rest);
    out
}

/// Whether the qualified segment at `i` is introduced by „in dieser SG8",
/// „in derselben SG8", „im selben SG12" — the phrase that names a scope.
fn introduced_by_demonstrative(words: &[&str], i: usize) -> bool {
    words[i.saturating_sub(4)..i].iter().any(|w| {
        matches!(
            w.to_lowercase().as_str(),
            "dieser" | "diesem" | "diese" | "dieses" | "derselben" | "demselben" | "selben"
        )
    })
}

/// Whether the clause relates two places rather than testing one.
///
/// Allgemeine Festlegungen 6.1d Kap. 6.5 leaves what the reader cannot read
/// undecided, and these are the phrases that say a second place is involved:
/// another occurrence („eine weitere SG36 … die Ziffer dort größer"), a
/// comparison between two („identisch", „größer ist als"), or a code list the
/// AHB names without printing („ein Antwortcode aus dem Cluster Zustimmung").
/// Reading any of them as „the element has a value" would answer a question
/// nobody asked.
fn names_a_relation(lower: &str) -> bool {
    [
        "eine weitere",
        "ein weiteres",
        "einer weiteren",
        "einem weiteren",
        // „Wenn zwei SG8 SEQ+Z45 …, mit derselben Zeitraum-ID im DE1050" —
        // the numeral quantifies over two occurrences and the „mit derselben"
        // names the key they have to share. „in derselben SG8" is a scope and
        // not a relation, which is why the „mit" is part of the phrase.
        "wenn zwei ",
        "wenn drei ",
        "mit derselben",
        "mit demselben",
        "identisch",
        "gleiche",
        "gleichen",
        "wie ein",
        "äßer ist als",
        "kleiner ist als",
        "aus dem cluster",
        // A code list the AHB names but does not print — „aus Codeliste der
        // Konfigurationen", „aus der Codeliste der Artikelnummern".
        "codeliste",
        "genannte",
        "genannten",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

/// Whether the word is a data-element reference (`DE1131`).
fn is_de_token(w: &str) -> bool {
    w.len() == 6 && w.starts_with("DE") && w[2..].chars().all(|c| c.is_ascii_digit())
}

/// Re-split a word that carries `=` with no space around it.
///
/// „Wenn in SG12 AJT DE4465=28" is the same comparison as „… DE4465 = 28",
/// and the AHBs print both. A `!=` or `<>` keeps its own token, so an operator
/// is never cut in half.
fn space_out_equals(words: &[&str]) -> Vec<String> {
    words
        .iter()
        .flat_map(|w| match w.split_once('=') {
            // „DE1373 =11" — the space fell on the other side of the operator.
            Some((lhs, rhs)) if lhs.is_empty() && !rhs.is_empty() && !rhs.starts_with('=') => {
                vec!["=".to_owned(), rhs.to_owned()]
            }
            Some((lhs, rhs))
                if !lhs.is_empty()
                    && !rhs.is_empty()
                    && !lhs.ends_with(['!', '<', '>'])
                    && !rhs.starts_with('=') =>
            {
                vec![lhs.to_owned(), "=".to_owned(), rhs.to_owned()]
            }
            _ => vec![(*w).to_owned()],
        })
        .collect()
}

/// „Wenn in diesem STS DE1131 = `E_0526`" / „… DE9013 <> `A01`".
///
/// The AHBs state an EBD-keyed rule as a **comparison**, not as a presence
/// test, and the whole IFTSTA Antwortcode family is written this way. Such a
/// clause carries no „vorhanden" at all, so it never reaches the element
/// readings in [`Voraussetzung::parse`] — it would fall out as `None` and the
/// rule would simply not be evaluated.
///
/// Anything after the value is ignored: the AHBs append the consequence
/// („…, dann ist nur der Code A01 möglich"), which says what the rule does
/// rather than when it applies.
fn parse_comparison(words: &[&str]) -> Option<Voraussetzung> {
    let spaced = space_out_equals(words);
    let words: &[&str] = &spaced.iter().map(String::as_str).collect::<Vec<_>>();
    let di = words.iter().position(|w| is_de_token(w))?;
    let negate = match *words.get(di + 1)? {
        "=" => false,
        "<>" | "\u{2260}" | "!=" => true,
        _ => return None,
    };
    // The Bedingungen column wraps, and the break lands wherever the line ran
    // out — inside a code list that is after a `/`, so „DE4465 = A01/A21/A22/
    // A23/A90/A96" arrives here as two words. A word ending in `/` continues
    // into the next; without this the list parses to an empty alternative and
    // the whole rule is refused.
    let mut joined = String::new();
    let mut i = di + 2;
    loop {
        joined.push_str(words.get(i)?);
        if !joined.ends_with('/') {
            break;
        }
        i += 1;
    }
    let value = joined
        .trim_end_matches([',', '.', ';', ')'])
        .trim_matches(['"', '„', '“', '”']);
    // „DE6411 = MON/ANN" lists alternatives the element may carry, the same
    // way „der Code TE / FX / AJ / AL" does; any one of them satisfies it.
    let values: Vec<String> = value.split('/').map(str::to_owned).collect();
    if values
        .iter()
        .any(|v| v.is_empty() || !v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    {
        return None;
    }
    let (scope, tag_idx) = locate_pattern(words);
    let seg = words[tag_idx?].trim_end_matches([',', '.', ';', ')']);
    let pattern = SegmentPattern::parse(seg)?;
    // „Wenn BGM DE1373 = 11 (Dokument nicht verfügbar) nicht vorhanden" is a
    // comparison the clause then negates; reading only the operator inverts
    // the rule.
    let tail = words[di + 2..].join(" ").to_lowercase();
    let negate = negate != tail.contains("nicht vorhanden");
    Some(Voraussetzung::ElementValue {
        suffix: false,
        scope,
        pattern,
        de: words[di][2..].to_owned(),
        values,
        negate,
    })
}

/// The group a Voraussetzung names as its scope and the index of the word that
/// carries the segment pattern (`PIA+Z02`, `QTY`).
///
/// „SG9" — or the AHB's „S9" — names a group; the first one named is the scope
/// („in derselben SG9 LIN das SG10 DTM+7 …"), unless a demonstrative points at
/// another one („Wenn SG10 CCI+6++ZA8 … in dieser SG8 vorhanden"), which names
/// the scope wherever it stands. A bare tag right after a group that is
/// followed by an article („SG27 LIN ein PIA+Z02", „S9 LIN das SG10 DTM+7")
/// only names the group; the pattern comes later.
fn locate_pattern(words: &[&str]) -> (Scope, Option<usize>) {
    // UTILMD AHB Strom 2.2 ch. 13.2 [238], [564]: IDE+24 members are siblings
    // of the IDE+Z01 header. Their presence is tested across the list.
    if words.get(1..3) == Some(&["SG4", "IDE+24"]) {
        return (Scope::Message, Some(2));
    }
    let mut scope = named_scope(words).map_or(Scope::Message, Scope::Group);
    let mut tag_idx: Option<usize> = None;
    let mut after_group = false;
    let is_tag = |w: &str| {
        let seg_part = w.split('+').next().unwrap_or("");
        seg_part.len() == 3 && seg_part.chars().all(|c| c.is_ascii_uppercase())
    };
    for (i, w) in words.iter().enumerate() {
        let w = w.trim_end_matches([',', '.', ';']);
        // „SG9" — or the AHB's „S9" — names a group; the first one named
        // is the scope („in derselben SG9 LIN das SG10 DTM+7 …").
        if let Some(n) = group_name(w) {
            if scope == Scope::Message {
                scope = Scope::Group(n);
            }
            after_group = true;
            continue;
        }
        if i > 0 && is_tag(w) {
            // „in derselben SG27 LIN ein PIA+Z02 …" / „S9 LIN das SG10
            // DTM+7": a bare tag after the group, followed by an article,
            // only names the group; the pattern comes later.
            let article = words.get(i + 1).is_some_and(|n| {
                matches!(
                    *n,
                    "das" | "der" | "die" | "ein" | "eine" | "einen" | "kein" | "keine"
                )
            });
            if after_group
                && !w.contains('+')
                && article
                && words[i + 1..].iter().any(|later| is_tag(later))
            {
                after_group = false;
                continue;
            }
            tag_idx = Some(i);
            break;
        }
        after_group = false;
    }
    (scope, tag_idx)
}

/// What a [`Voraussetzung::ElementShape`] asks of the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueShape {
    /// It satisfies a Formatbedingung — `[950]` Marktlokations-ID, `[951]`
    /// Zählpunktbezeichnung, `[960]` Netzlokations-ID, `[961]` SR-ID.
    Format(&'static str),
    /// „genau N Stellen" — a length, and deliberately nothing more. The AHB
    /// uses it where it means the Marktlokations-ID, but what it *says* is the
    /// length, and a value of the right length with a bad check digit still
    /// satisfies the Voraussetzung it states.
    Length(usize),
    /// „Wenn Wert in SG7 RFF+AGK DE1154 vorhanden" / „Wenn im selben SG12 NAD
    /// DE3124 nicht vorhanden" — the element carries a value, whatever it is.
    ///
    /// Distinct from asking whether the surrounding segment exists, which
    /// answers a different question: a `NAD` exists in almost every message,
    /// and DE 3124 inside it usually does not.
    Any,
}

impl ValueShape {
    /// Whether `value` has this shape.
    #[must_use]
    pub fn holds(&self, value: &str) -> bool {
        match self {
            // The shapes a Voraussetzung names are identifiers ([950],
            // [951], [960], [961]), which carry no decimal mark.
            Self::Format(id) => {
                super::formatbedingung::evaluate(id, value, '.')
                    == super::formatbedingung::FormatVerdict::Holds
            }
            Self::Length(n) => value.chars().count() == *n,
            Self::Any => !value.is_empty(),
        }
    }
}

/// The three ways an AHB names the value a data element must carry.
///
/// Without these the clause falls through to the segment pattern alone and the
/// Voraussetzung becomes „a COM exists" — true of almost every message. That is
/// wrong in both directions: it fires rules the element does not trigger and it
/// satisfies rules the element does.
fn parse_element_value(
    words: &[&str],
    lower: &str,
    di: usize,
    seg_word: &str,
    scope: Scope,
    negate: bool,
) -> Option<Voraussetzung> {
    let pattern = SegmentPattern::parse(seg_word)?;
    let de = words[di][2..].to_owned();
    // „TAG DExxxx mit Wert v" — also „TAG (…) das DExxxx mit dem Wert v".
    if lower.contains(" mit wert ") || lower.contains(" mit dem wert ") {
        let v_idx = words.iter().position(|w| *w == "Wert")?;
        let value = words
            .get(v_idx + 1)?
            .trim_end_matches([',', '.', ';', ')'])
            .trim_matches(['"', '„', '“', '”'])
            .to_owned();
        return Some(Voraussetzung::ElementValue {
            suffix: lower.contains("letzten beiden stellen"),
            scope,
            pattern,
            de,
            values: vec![value],
            negate,
        });
    }
    // „… DExxxx … der Code EM vorhanden", „… der Code TE / FX / AJ / AL …",
    // „… in DE6411 KWH/K3 vorhanden", „… der Code Z35 … im DE1153 vorhanden".
    let values = code_alternatives(words, di, &pattern.tag);
    if !values.is_empty() {
        return Some(Voraussetzung::ElementValue {
            suffix: false,
            scope,
            pattern,
            de,
            values,
            negate,
        });
    }
    // „Wenn UNH DE0070 (Übermittlungsfolgenummer) mit 1 vorhanden" — the value
    // carries no „Wert"/„Code" label, so only the shape `mit <v> vorhanden`
    // identifies it.
    let i = (0..words.len()).find(|&i| {
        words[i].eq_ignore_ascii_case("mit")
            && words
                .get(i + 2)
                .is_some_and(|w| w.to_lowercase().starts_with("vorhanden"))
    })?;
    let value = words.get(i + 1)?;
    if !value.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(Voraussetzung::ElementValue {
        suffix: false,
        scope,
        pattern,
        de,
        values: vec![(*value).to_owned()],
        negate,
    })
}

/// „… die ID einer Marktlokation angegeben ist" / „… genau 11 Stellen".
///
/// Neither carries „vorhanden", so both have to be read before the gate in
/// [`Voraussetzung::parse`] refuses them — the same reason
/// [`parse_comparison`] runs there.
fn parse_value_shape(words: &[&str]) -> Option<Voraussetzung> {
    let lower: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let shape = if let Some(i) = lower.iter().position(|w| w == "genau") {
        // „genau 11 Stellen"
        if !lower.get(i + 2)?.starts_with("stellen") {
            return None;
        }
        ValueShape::Length(lower.get(i + 1)?.parse().ok()?)
    } else {
        // „die ID der/einer <Objekt> angegeben ist"
        let i = lower
            .windows(2)
            .position(|w| w[0] == "angegeben" && w[1].starts_with("ist"))?;
        let id = lower.iter().position(|w| w == "id")?;
        if id + 2 >= i || !matches!(lower[id + 1].as_str(), "der" | "einer") {
            return None;
        }
        let object = lower[id + 2..i].join(" ");
        ValueShape::Format(match object.as_str() {
            "marktlokation" => "950",
            "messlokation" => "951",
            "netzlokation" => "960",
            "steuerbaren ressource" | "steuerbare ressource" => "961",
            _ => return None,
        })
    };
    let (scope, tag_idx) = locate_pattern(words);
    let pattern = SegmentPattern::parse(words[tag_idx?].trim_end_matches([',', '.', ';', ')']))?;
    let de = words.iter().find(|w| is_de_token(w))?;
    Some(Voraussetzung::ElementShape {
        scope,
        pattern,
        de: de[2..].to_owned(),
        shape,
        negate: false,
    })
}

/// Whether a Bedingung predicates the Marktrolle of an MP-ID („… mit Rolle
/// MSB …", „… in der Rolle LF"). The role an MP-ID holds is not in the
/// message, so such a Bedingung is read as [`Voraussetzung::Partner`] and
/// decided only from the caller's [`PartnerContext`].
#[must_use]
pub fn predicates_a_role(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("mp-id") && (lower.contains(" mit rolle ") || lower.contains(" in der rolle "))
}

impl Voraussetzung {
    fn z32_article_shape(tail: &str) -> Option<Self> {
        let (shape, _) = tail.split_once(',')?;
        Some(Self::Z32ArticleShape {
            modern: match shape {
                "n1-n2-n1-n3" => true,
                "n13" => false,
                _ => return None,
            },
        })
    }

    fn code_list_predicate(t: &str) -> Option<Self> {
        if let Some(tail) = t.strip_prefix(r#"Wenn der Code im DE3207 in der "EDI@Energy Codeliste der europäischen Ländercodes" in der Spalte "PLZ vorhanden" ein "X" "#)
            && matches!(tail, "aufgeführt ist" | "enthält")
        {
            return Some(Self::InCodeList(super::CodeListColumn::PostalCodePresent));
        }
        // UTILMD AHB Strom 2.1 ch. 8.2 p. 80 and 2.2 ch. 8.2 p. 72 print “m PIA+5”.
        if t == "Wenn in derselben SG8 SEQ+Z79 m PIA+5 (Erforderliches Produkt) DE7140 ein Produkt- Code genannt ist, der in der Codeliste der Konfigurationen im Kapitel 6.1 \"Anmeldung einer Zuordnung des LFN (UTILMD)\" in der Spalte \"Wertedetails für Position\" die ggf. enthaltene Bedingung erfüllt ist"
        {
            return Some(Self::ProductValueRequired);
        }
        None
    }

    fn joined_groups(t: &str) -> Option<Self> {
        // UTILMD AHB Strom 2.2 ch. 9.1.10 pp. 393–394 and ch. 9.5 p. 938.
        if let Some(tail) = t.strip_prefix("Wenn der Objektcode im RFF+Z33 (Referenz auf den Objektcode in der Lokationsbündelstruktur) im DE1154 derselben SG8 SEQ+") {
            let tail = tail.replace("/ ", "/").replace(" /", "/");
            let (own, tail) = tail.split_once(" (Zuordnung Lokation zum Objektcode des Lokationsbündels) in einem weiteren SG8 SEQ+")?;
            let (other, keys) = tail.split_once(' ')?;
            let keys = keys.strip_prefix("(Zuordnung Lokation zum Objektcode des Lokationsbündels) ").unwrap_or(keys);
            if own != other { return None; }
            let (codes, same_period, same_position): (&[_], _, _) = match (own, keys) {
                ("Z58", "mit derselben fortlaufenden Nummer vorhanden ist") => (&["Z58"], false, true),
                ("Z58/ZC9/ZD0", "mit derselben fortlaufenden Nummer im DE1156 des SG8 RFF, der selben Zeitraum-ID im DE1050 sowie identischen Codes im DE1229 des SG8 SEQ vorhanden ist") => (&["Z58","ZC9","ZD0"], true, true),
                ("Z58/ZC9/ZD0/ZD6", "mit identischem Code im DE1229 vorhanden ist") => (&["Z58","ZC9","ZD0","ZD6"],false,false),
                ("Z58/ZC9/ZD0/ZD6", "und identischer Zeitraum-ID im DE1050 sowie identischen Codes im DE1229 des SG8 SEQ vorhanden ist" | "mit der selben Zeitraum-ID sowie mit identischem Code im DE1229 vorhanden ist") => (&["Z58","ZC9","ZD0","ZD6"],true,false),
                _ => return None,
            };
            return Some(Self::MatchingBundleObject { codes, same_period, same_position });
        }
        // UTILMD AHB Strom 2.2 ch. 8.12 pp. 195, 197: both articles name the same period.
        if let Some(pair) = t.strip_prefix("Wenn zwei SG8 SEQ+Z45 (Netznutzungsabrechnungsdaten der Marktlokation), mit derselben Zeitraum-ID im DE1050, mit Artikel-ID im SG8 PIA+Z02 (Gruppenartikel-ID / Artikel-ID), eine SG8 mit ") {
            let (first, counterparts): (_, &[_]) = match pair.replace("- ", "-").as_str() {
                "1-02-0-017 und eine mit 1-02-0-018 vorhanden" => ("1-02-0-017", &["1-02-0-018"]),
                "1-02-0-002 und eine mit 1-02-0-003/004 vorhanden" => ("1-02-0-002", &["1-02-0-003", "1-02-0-004"]),
                _ => return None,
            };
            return Some(Self::PeriodArticlePair { first, counterparts });
        }
        None
    }

    fn domain_predicate(text: &str) -> Option<Self> {
        if matches!(
            text,
            "Wenn in einem SG5 IDE+24 nur eine SEQ+Z37 mit einer SG8 RFF+Z19 (Messlokation) und derselben Zeitraum-ID vorhanden ist"
                | "Wenn in einem SG5 IDE+24 nur eine SEQ+Z37 mit einer SG8 RFF+Z19 (Messlokation) und der selben Zeitraum-ID vorhanden ist"
        ) {
            return Some(Self::SingleMeteringStep);
        }
        PeriodStart::parse(text)
            .map(Self::PeriodStart)
            .or_else(|| PriceRange::parse(text).map(Self::PriceRange))
            .or_else(|| FormulaOperators::parse(text).map(Self::FormulaOperators))
            .or_else(|| Self::joined_groups(text))
            .or_else(|| Self::code_list_predicate(text))
    }

    /// Read the Voraussetzung shapes the AHBs use. `None` for anything else.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        // A pattern the AHB wraps across lines comes back as `1- 1?:1.9.0`;
        // the space after a separator inside it is the page's, not the wire's.
        let joined = join_wrapped_pattern(text);
        let t = joined.trim();
        let lower = t.to_lowercase();
        if !lower.starts_with("wenn ") {
            return None;
        }
        if let Some(tail) = t.strip_prefix("Wenn BGM DE1001 = Z32 und LIN DE7140 im Format ") {
            return Self::z32_article_shape(tail);
        }
        if let Some(predicate) = Self::domain_predicate(t) {
            return Some(predicate);
        }
        // „Wenn MP-ID in SG2 NAD+MS mit Rolle MSB nicht vorhanden" names the
        // Marktrolle the sender's MP-ID holds, not whether `NAD+MS` is there:
        // the segment is in every message, and the role is not on the wire.
        // Read as a presence test it decides the Bedingung the same way for
        // every sender — ORDERS 17004 then refuses a LF's `IMD++Z46`.
        if predicates_a_role(t) || (lower.contains("mp-id") && lower.contains("sparte")) {
            return parse_partner(t);
        }
        let words: Vec<&str> = t.split_whitespace().collect();
        // A comparison states its Voraussetzung without the word „vorhanden",
        // so it has to be read before the gate below refuses it.
        if let Some(v) = parse_comparison(&words) {
            return Some(v);
        }
        // „… die ID einer Marktlokation angegeben ist" and „… genau 11
        // Stellen" carry no „vorhanden" either.
        if let Some(v) = parse_value_shape(&words) {
            return Some(v);
        }
        if !lower.contains("vorhanden") {
            return None;
        }
        // „in keinem SG8 SEQ+Z79 … vorhanden ist" negates as surely as „nicht
        // vorhanden" does. The quantifier phrase is matched rather than the
        // bare „kein", because „Keine Daten" is the name of a code in several
        // Bedingungen and negating on it would invert them.
        let negate = lower.contains(" nicht vorhanden")
            || lower.contains(" in keinem ")
            || lower.contains(" in keiner ")
            || lower.contains(" in keinen ")
            || words
                .get(1)
                .is_some_and(|w| matches!(*w, "kein" | "keine" | "keinen" | "nicht"));
        // Scope: „in dieser SG4", „in derselben SG8", „im selben SG12", or a
        // leading group name before the segment.
        let (scope, tag_idx) = locate_pattern(&words);
        let ti = tag_idx?;
        // Several qualified segments in one clause are either a **path** —
        // „in dieser SG8 SEQ+Z01 SG10 CCI+++ZA6 … CAV+E02 vorhanden", the
        // place named by where it sits — or a **join**: „Wenn eine andere SG8
        // SEQ+Z27 …, mit dem RFF+Z18 … referenziert". A path is read as a
        // chain; a join is what Kap. 6.5 leaves undecided, and
        // [`names_a_relation`] is what tells them apart.
        if lower.starts_with("wenn nicht dieselbe mp-id in sg2 ") {
            let (patterns, alternatives) = segment_chain(&words, ti)?;
            let path: [SegmentPattern; 4] = patterns.try_into().ok()?;
            return (!alternatives
                && path.each_ref().map(|p| p.tag.as_str()) == ["NAD", "SEQ", "CCI", "CAV"]
                && t.contains("CCI+++ZB3")
                && t.contains("CAV+Z91"))
            .then(|| Self::AssignedMsbDiffers {
                path: Box::new(path),
            });
        }
        if names_a_relation(&lower) {
            return None;
        }
        let seg_word = words[ti].trim_end_matches([',', '.', ';', ')']);
        // „TAG DExxxx mit Wert v" — also „TAG (…) das DExxxx mit dem Wert v".
        //
        // The whole clause is searched, not only what follows the tag: „Wenn im
        // DE3155 in demselben COM …" names the element first and the segment
        // after it, and that word order is the common one.
        let de_idx = words
            .iter()
            .enumerate()
            .find(|(_, w)| is_de_token(w))
            .map(|(i, _)| i);
        if let Some(di) = de_idx
            && let Some(v) =
                parse_element_value(&words, &lower, di, seg_word, scope.clone(), negate)
        {
            return Some(v);
        }
        // The chain: every qualified segment the clause names, in the order it
        // names them. A single one is the ordinary presence test.
        let (mut patterns, alternatives) = segment_chain(&words, ti)?;
        let pattern = patterns.first()?.clone();
        match repetition(&lower, &scope, &pattern) {
            Repetition::Count(v) => return Some(v),
            Repetition::Unreadable => return None,
            Repetition::None => {}
        }
        if lower.contains("mal vorhanden") && !lower.contains("einmal vorhanden") {
            return None;
        }
        // A clause that names a data element is about that element, never
        // about the segment around it. „Wenn im selben SG12 NAD DE3124 nicht
        // vorhanden" asks whether *this* NAD carries DE 3124; read as the
        // segment it becomes „no NAD at all", which is false in almost every
        // message and inverts the rule.
        //
        // Where nothing more than „is there a value" can be read, that is what
        // is read; where even that cannot be — a join between two places, a
        // code cluster the AHB names but does not list — the answer is
        // `None`, which the evaluator treats as `Unknown` and which permits.
        if let Some(di) = de_idx {
            if names_a_relation(&lower) {
                return None;
            }
            return Some(Self::ElementShape {
                scope,
                pattern,
                de: words[di][2..].to_owned(),
                shape: ValueShape::Any,
                negate,
            });
        }
        if !alternatives {
            attach_named_cav_code(&words, &mut patterns);
        }
        Some(Self::Present {
            scope,
            patterns,
            alternatives,
            negate,
        })
    }
}

/// What a clause says about how often its segment occurs.
enum Repetition {
    /// It states no repetition.
    None,
    /// „mehr als n-mal" / „fünfmal vorhanden", read.
    Count(Voraussetzung),
    /// It names a count that does not read.
    Unreadable,
}

/// Read a „mehr als n-mal" / „fünfmal vorhanden" clause.
fn repetition(lower: &str, scope: &Scope, pattern: &SegmentPattern) -> Repetition {
    let count = |more_than| {
        Repetition::Count(Voraussetzung::Count {
            scope: scope.clone(),
            pattern: pattern.clone(),
            more_than,
        })
    };
    // The AHB breaks a word at its hyphen („mehr als drei- mal", UTILMD AHB
    // Strom 2.2 Bedingung [69]), so the halves are joined first.
    if let Some(i) = lower.find("mehr als ") {
        let rest = lower[i + 9..].replace("- ", "");
        return match rest.split_whitespace().next().unwrap_or("") {
            "einmal" => count(1),
            "zweimal" | "zwei" => count(2),
            "dreimal" | "drei" => count(3),
            "viermal" | "vier" => count(4),
            _ => Repetition::Unreadable,
        };
    }
    // „fünfmal vorhanden" (Bedingung [70]: the fifth Strom `SEQ+ZH0`, the
    // fifth Gas `CCI+Z19`) reads as „mehr als viermal": both places are capped
    // at five, so a sixth is refused by the Wiederholbarkeit.
    if lower.contains(" fünfmal vorhanden") {
        return count(4);
    }
    Repetition::None
}

/// „… CCI+Z66/CAV+ZH9 (…) der Code 9991000002933 (…) vorhanden" (Bedingung
/// [67]) names the code the path's `CAV` carries in DE 7110, its fourth
/// component. Dropped, the path reads „any Produkteigenschaft", and every
/// Paket with one would switch the Marktlokation group off.
fn attach_named_cav_code(words: &[&str], patterns: &mut [SegmentPattern]) {
    let Some(last) = patterns.last_mut().filter(|p| p.tag == "CAV") else {
        return;
    };
    let code = words
        .windows(2)
        .filter(|w| w[0].eq_ignore_ascii_case("code"))
        .map(|w| w[1].trim_matches(|c: char| !c.is_ascii_alphanumeric()))
        .find(|c| {
            !c.is_empty()
                && c.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        });
    if let (Some(code), Some(first)) = (code, last.elements.first_mut()) {
        first.resize(4, None);
        first[3] = Some(vec![code.to_owned()]);
    }
}

/// The code alternatives a Voraussetzung lists after its `DExxxx` reference.
///
/// A code is an uppercase token of two to four characters or a run of six or
/// more digits; `/` separates alternatives of one list and is split here so
/// „TE / FX / AJ / AL" and „KWH/K3" read the same. Scanning stops at
/// „vorhanden", which ends the clause.
///
/// `tag` is the segment the clause already named and is skipped, because a tag
/// is uppercase and three characters and would otherwise read as a code; so is
/// a `SGnn` group name, for the same reason. A clause with no code left after
/// that yields nothing, and the caller keeps the segment-presence reading it
/// would have had anyway.
fn code_alternatives(words: &[&str], de_idx: usize, tag: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut labelled = false;
    for (i, w) in words.iter().enumerate() {
        let bare = w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/');
        if bare.eq_ignore_ascii_case("vorhanden")
            || (bare == "nicht" && words.get(i + 1).is_some_and(|w| w.starts_with("vorhanden")))
        {
            break;
        }
        // „der Code 293", „mit dem Wert 1", „einer der Codes 1-01-6-005 /
        // 1-01-9-001 …" — the AHB names what follows, so it is a value
        // whatever it looks like, and the run continues over the `/`
        // separators the column sets as their own words.
        if matches!(
            bare.to_lowercase().as_str(),
            "code" | "codes" | "wert" | "werte"
        ) {
            labelled = true;
            continue;
        }
        if i == de_idx {
            continue;
        }
        if bare == "/" {
            continue;
        }
        let mut took = false;
        for part in bare.split('/') {
            let part = part.trim_matches('-');
            if part.is_empty()
                || part == tag
                || (part.starts_with("SG") && part[2..].chars().all(|c| c.is_ascii_digit()))
            {
                continue;
            }
            let body = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
            if !part.chars().all(body) {
                continue;
            }
            let upper_code = (2..=4).contains(&part.len())
                && part
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                && part.chars().any(|c| c.is_ascii_uppercase());
            let numeric_code = part.len() >= 6 && part.chars().all(|c| c.is_ascii_digit());
            // A dashed Artikel-ID (`1-01-6-005`) is a value wherever it
            // stands; nothing else in a Bedingung is written that way.
            let artikel_id = part.contains('-')
                && part.split('-').count() >= 3
                && part.chars().all(|c| c.is_ascii_digit() || c == '-');
            if (upper_code || numeric_code || artikel_id || labelled)
                && !out.iter().any(|o| o == part)
            {
                out.push(part.to_owned());
                took = true;
            }
        }
        // The labelled run ends at the first word that is not a value.
        if labelled && !took {
            labelled = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spacing_before_a_closing_bracket_preserves_the_reference() {
        assert_eq!(
            Expr::parse("[91] ⊻ [92 ]⊻ [105]").unwrap(),
            Expr::parse("[91] ⊻ [92] ⊻ [105]").unwrap()
        );
    }

    #[test]
    fn a_role_qualified_country_clause_keeps_its_qualifier_and_literal() {
        let Some(Voraussetzung::ElementValue {
            pattern,
            values,
            negate,
            ..
        }) = Voraussetzung::parse(
            "Wenn SG4 NAD+DDM (Netzbetreiber) DE3207 der Code „DE“ nicht vorhanden ist",
        )
        else {
            panic!("expected a country comparison")
        };
        assert_eq!(pattern, SegmentPattern::parse("NAD+DDM").unwrap());
        assert_eq!(values, ["DE"]);
        assert!(negate);
    }

    #[test]
    fn statuses_parse() {
        let s = Status::parse("Muss [10] ∧ [11]").unwrap();
        assert_eq!(s.kind, StatusKind::Muss);
        assert_eq!(s.expr.unwrap().to_string(), "[10] ∧ [11]");
        assert_eq!(Status::parse("X").unwrap().expr, None);
        assert!(Status::parse("[10] ∧").is_none());
        let s = Status::parse("Muss [7] ∧ ([577] ⊻ [UB1])").unwrap();
        assert_eq!(s.expr.unwrap().to_string(), "[7] ∧ ([577] ⊻ [UB1])");
        let s = Status::parse("X [931] [494]").unwrap();
        assert_eq!(s.expr.unwrap().to_string(), "[931] [494]");
    }

    #[test]
    fn juxtaposition_binds_tighter_than_the_operators() {
        // Kap. 6.4.6: the Formatbedingung attaches to the bracketed group
        // right of it, not to the whole chain.
        let e = Expr::parse("[2] ∧ ([3] ∨ [4])[901] ∧ [555]").unwrap();
        assert_eq!(e.to_string(), "[2] ∧ ([3] ∨ [4]) [901] ∧ [555]");
        let Expr::And(v) = &e else { panic!("{e}") };
        assert_eq!(v.len(), 3);
        assert!(matches!(v[1], Expr::Then(_)), "{e}");
        // A juxtaposition inside a choice stays inside it.
        let e = Expr::parse("[5] ∨ [930][6]").unwrap();
        let Expr::Or(v) = &e else { panic!("{e}") };
        assert!(matches!(v[1], Expr::Then(_)), "{e}");
    }

    /// Kap. 6.4.6: formats standing before Voraussetzungen apply whenever those
    /// are met, so a choice among them does not lift the format off a branch.
    #[test]
    fn leading_formats_apply_to_every_voraussetzung_after_them() {
        use super::super::formatbedingung::violations;
        for (text, grouped) in [
            (
                "[914] ∧ [937] [127] ⊻ [128]",
                "([914] ∧ [937]) ([127] ⊻ [128])",
            ),
            (
                "[950] ([32] ∧ [33]) ⊻ [141]",
                "[950] (([32] ∧ [33]) ⊻ [141])",
            ),
            ("[931] [1] ⊻ [932] [2]", "([931] [1]) ⊻ ([932] [2])"),
            ("([931][60]) ⊻ [61]", "([931] [60]) ⊻ [61]"),
            ("[931] [1] ∧ [2]", "[931] [1] ∧ [2]"),
            ("[UB2] ∧ [209] ⊻ [44]", "([UB2] ∧ [209]) ⊻ [44]"),
        ] {
            let e = Expr::parse(text).unwrap();
            assert_eq!(e.to_string(), grouped, "{text}");
            assert_eq!(Expr::parse(grouped), Ok(e), "{grouped} reads back");
        }
        let e = Expr::parse("[914] ∧ [937] [127] ⊻ [128]").unwrap();
        for (value, refused) in [("3", false), ("0", true), ("1.5", true)] {
            assert_eq!(!violations(&e, value, '.').is_empty(), refused, "{value}");
        }
    }

    /// Whether the chain at `pos` cites a Voraussetzung or a Paket, and whether
    /// it or a chain inside it joins such operands by different operators.
    fn needs_weighting(toks: &[Tok], pos: &mut usize) -> (bool, bool) {
        let (mut found, mut any) = (false, false);
        let (mut operand, mut pending, mut joining) = (false, Vec::new(), Vec::new());
        while let Some(tok) = toks.get(*pos) {
            *pos += 1;
            match tok {
                Tok::Cond(id) => operand |= Expr::Cond(id.clone()).gates(),
                Tok::Open => {
                    let (gates, inner) = needs_weighting(toks, pos);
                    operand |= gates;
                    found |= inner;
                }
                Tok::Close => break,
                op => {
                    if operand {
                        joining.append(&mut pending);
                        any = true;
                    }
                    if any {
                        pending.push(op.clone());
                    }
                    operand = false;
                }
            }
        }
        if operand {
            joining.append(&mut pending);
        }
        (
            any || operand,
            found || joining.iter().any(|op| *op != joining[0]),
        )
    }

    /// An expression that mixes operators without the parentheses Kap. 6.4.6
    /// requires has no published reading, so each one shipped is a decision.
    ///
    /// The one there is: ORDERS AHB 1.1a prints `(([6] ⊻ [7]) ∧ ([2] ∧ [18]) ⊻
    /// [19])` for PID 17102, and the next edition, 1.1b, drops the `[6] ⊻ [7]`
    /// and leaves `[19]` standing alone — the left-to-right reading.
    #[test]
    fn every_shipped_expression_that_lacks_weighting_is_known() {
        fn strings<'a>(v: &'a serde_json::Value, out: &mut Vec<&'a str>) {
            match v {
                serde_json::Value::Object(m) => m.values().for_each(|v| strings(v, out)),
                serde_json::Value::Array(a) => a.iter().for_each(|v| strings(v, out)),
                serde_json::Value::String(s) => out.push(s),
                _ => {}
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles");
        let read = |path: std::path::PathBuf| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
        };
        let sources = read(root.join("sources.json"));
        let mut checked = 0;
        let mut unweighted = Vec::new();
        for profile in sources["profiles"].as_object().unwrap().keys() {
            let ahb = read(root.join(profile).join("ahb.json"));
            let mut texts = Vec::new();
            strings(&ahb["anwendungsfaelle"], &mut texts);
            strings(&ahb["packages"], &mut texts);
            for text in texts {
                let expression = text.split_once(' ').map_or(text, |(word, rest)| {
                    if StatusKind::parse_word(word).is_some() {
                        rest
                    } else {
                        text
                    }
                });
                if !expression.contains('[') || Expr::parse(expression).is_err() {
                    continue;
                }
                checked += 1;
                if needs_weighting(&lex(expression).unwrap(), &mut 0).1 {
                    unweighted.push((profile.as_str(), expression.to_owned()));
                }
            }
        }
        assert!(checked > 20_000, "only {checked} expressions read");
        let known = "([950] [521] ∧ ([21] ⊻ [24] ⊻ [51] ⊻ ([18] ∧ [493] ∧ [6]))) ⊻ \
                     ([951] [522] ∧ (([6] ⊻ [7]) ∧ ([2] ∧ [18]) ⊻ [19])) ⊻ \
                     ([950] [523] ∧ [492] ∧ [51])";
        assert_eq!(unweighted, [("orders/fv20260401", known.to_owned())]);
    }

    /// „genau nur eine Bedingung“ (Kap. 6.4.6) is a statement about the whole
    /// `⊻` chain, not the parity a pairwise evaluation gives for three.
    #[test]
    fn a_chain_of_exclusive_choices_admits_exactly_one() {
        let e = Expr::parse("[46] ⊻ [47] ⊻ [48]").unwrap();
        for (met, expected) in [
            (&["47"][..], Truth::True),
            (&["46", "47"], Truth::False),
            (&["46", "47", "48"], Truth::False),
            (&[], Truth::False),
        ] {
            let value = |id: &str| {
                if met.contains(&id) {
                    Truth::True
                } else {
                    Truth::False
                }
            };
            assert_eq!(e.eval(&mut answers(value)), Ok(expected), "{met:?}");
        }
    }

    #[test]
    fn truncated_expressions_are_refused() {
        // A PDF column break cuts an expression in half; the fragment must
        // not parse into a different, valid-looking one.
        for text in [
            "[321]) ∨",
            "([67] ∧ ([529] ∨",
            "([UB1] ∧ ⊻ [272]",
            "[74]) ∨ ∧ [524]",
            "∨ [508]",
            "[492] ∧ [27] ∧",
        ] {
            assert!(Expr::parse(text).is_err(), "{text:?} must not read");
        }
        assert_eq!(Expr::parse("[10] & [11]"), Err(ExprError::Stray('&')));
        assert_eq!(Expr::parse("[10"), Err(ExprError::Unterminated));
        assert_eq!(Expr::parse("[9 2]"), Err(ExprError::Stray(' ')));
        assert_eq!(Expr::parse("[91[92]"), Err(ExprError::Stray('[')));
        assert_eq!(Expr::parse("([10]"), Err(ExprError::Parentheses));
    }

    /// The oracle of a test: a fixed value per Bedingung, never an error.
    fn answers(f: impl Fn(&str) -> Truth) -> impl FnMut(&str) -> Result<Truth, EvalError> {
        move |c: &str| Ok(f(c))
    }

    #[test]
    fn expressions_evaluate_with_neutral_hinweise() {
        let e = Expr::parse("[10] ∧ [519]").unwrap();
        let mut o = answers(|c| match c {
            "10" => Truth::True,
            "519" => Truth::Neutral,
            _ => Truth::Unknown,
        });
        assert_eq!(e.eval(&mut o), Ok(Truth::True));
        let e = Expr::parse("[10] ⊻ [11]").unwrap();
        let mut o = answers(|c| if c == "10" { Truth::True } else { Truth::False });
        assert_eq!(e.eval(&mut o), Ok(Truth::True));
        let mut o = answers(|_| Truth::True);
        assert_eq!(e.eval(&mut o), Ok(Truth::False));
        let e = Expr::parse("[1] ∨ [2]").unwrap();
        let mut o = answers(|c| {
            if c == "1" {
                Truth::Unknown
            } else {
                Truth::False
            }
        });
        assert_eq!(e.eval(&mut o), Ok(Truth::Unknown));
        // Kap. 6.4.6: the Hinweis part of a choice is not part of the
        // Voraussetzung — it drops out instead of deciding the choice.
        let e = Expr::parse("[10] ∨ [519]").unwrap();
        let mut o = answers(|c| match c {
            "10" => Truth::False,
            _ => Truth::Neutral,
        });
        assert_eq!(e.eval(&mut o), Ok(Truth::False));
        // A Formatbedingung is joined by juxtaposition and a Zeitpunktangabe
        // by `∧`; a choice against one has no reading.
        let e = Expr::parse("[10] ∨ [931]").unwrap();
        let mut o = answers(|c| match c {
            "10" => Truth::True,
            _ => Truth::Neutral,
        });
        assert_eq!(e.eval(&mut o), Err(EvalError::ChoiceOverNeutral));
        // Two Formatbedingungen may exclude each other with `⊻`.
        let e = Expr::parse("[932] ⊻ [933]").unwrap();
        let mut o = answers(|_| Truth::Neutral);
        assert_eq!(e.eval(&mut o), Ok(Truth::Neutral));
    }

    #[test]
    fn and_keeps_the_reference_truth_table() {
        // The four-valued table Hochfrequenz's `ahbicht` states in
        // `ConditionFulfilledValue.__and__` (MIT): neutral is the identity,
        // and an unfulfilled operand settles the conjunction whatever the
        // rest is.
        let e = Expr::parse("[1] ∧ [2]").unwrap();
        for (a, b, want) in [
            (Truth::Unknown, Truth::False, Truth::False),
            (Truth::Unknown, Truth::True, Truth::Unknown),
            (Truth::Neutral, Truth::True, Truth::True),
            (Truth::Neutral, Truth::Neutral, Truth::Neutral),
            (Truth::True, Truth::True, Truth::True),
        ] {
            let mut o = answers(move |c| if c == "1" { a } else { b });
            assert_eq!(e.eval(&mut o), Ok(want), "{a:?} ∧ {b:?}");
        }
        let e = Expr::parse("[1] ∨ [2]").unwrap();
        for (a, b, want) in [
            (Truth::Unknown, Truth::False, Truth::Unknown),
            (Truth::Unknown, Truth::True, Truth::True),
            (Truth::False, Truth::False, Truth::False),
        ] {
            let mut o = answers(move |c| if c == "1" { a } else { b });
            assert_eq!(e.eval(&mut o), Ok(want), "{a:?} ∨ {b:?}");
        }
    }

    #[test]
    fn paketmerkmale_read() {
        assert_eq!(
            Paket::parse("1P0..1"),
            Some(Paket {
                id: "1P".into(),
                min: 0,
                max: Some(1)
            })
        );
        assert_eq!(
            Paket::parse("10P1..1"),
            Some(Paket {
                id: "10P".into(),
                min: 1,
                max: Some(1)
            })
        );
        assert_eq!(
            Paket::parse("2P0..n"),
            Some(Paket {
                id: "2P".into(),
                min: 0,
                max: None
            })
        );
        assert_eq!(Paket::parse("UB1"), None);
        let e = Expr::parse("[2P1..2] ⊻ [3P0..2]").unwrap();
        let ids: Vec<String> = e.pakete().into_iter().map(|p| p.id).collect();
        assert_eq!(ids, ["2P", "3P"]);
    }

    #[test]
    fn condition_kinds_by_range() {
        assert_eq!(ConditionKind::of("10"), ConditionKind::Voraussetzung);
        assert_eq!(ConditionKind::of("519"), ConditionKind::Hinweis);
        assert_eq!(ConditionKind::of("931"), ConditionKind::Format);
        assert_eq!(ConditionKind::of("2061"), ConditionKind::Wiederholbarkeit);
        assert_eq!(ConditionKind::of("UB1"), ConditionKind::Zeitpunkt);
        assert_eq!(ConditionKind::of("1P0..1"), ConditionKind::Paket);
    }

    fn seg(edi: &str) -> edifact::OwnedSegment {
        edifact::from_bytes(edi.as_bytes())
            .next()
            .unwrap()
            .unwrap()
            .into_owned()
    }

    /// „Wenn IMD+Z01 vorhanden" names the Abonnement the ORDERS MIG 1.4c
    /// (S. 20) puts in DE 7081 with DE 7077 unused: anchored in that layout,
    /// the pattern matches `IMD++Z01` and not `IMD+Z01`. A code the layout
    /// admits where it is written stays there.
    #[test]
    fn a_code_is_read_in_the_element_the_mig_lists_it_under() {
        let layout: super::super::model::SegmentNode = serde_json::from_value(serde_json::json!({
            "nr": "00009", "tag": "IMD", "status": "D", "max": 1,
            "elements": [
                {"id": "7077", "status": "N"},
                {"id": "C272", "status": "R", "components": [
                    {"id": "7081", "status": "R",
                     "codes": [{"code": "Z01"}, {"code": "Z02"}, {"code": "Z03"}]}
                ]}
            ]
        }))
        .expect("layout");
        let written = SegmentPattern::parse("IMD+Z01").expect("pattern");
        assert!(written.matches(&seg("IMD+Z01'")));
        assert!(!written.matches(&seg("IMD++Z01'")));
        let anchored = written.anchored(std::slice::from_ref(&layout));
        assert!(anchored.matches(&seg("IMD++Z01'")));
        assert!(!anchored.matches(&seg("IMD++Z02'")));
        let already = SegmentPattern::parse("IMD++Z02/Z03").expect("pattern");
        assert_eq!(already.anchored(std::slice::from_ref(&layout)), already);
        let other_tag = SegmentPattern::parse("STS+Z01").expect("pattern");
        assert_eq!(other_tag.anchored(std::slice::from_ref(&layout)), other_tag);
    }

    /// The AHB drops an empty element: „STS+E01+ZG2" is `STS+E01++ZG2` where
    /// `C555` is „Nicht benutzt"; and a column that broke an EBD number or an
    /// alternative's slash is read whole.
    #[test]
    fn a_dropped_element_and_a_wrapped_code_are_read_as_the_mig_lays_them_out() {
        let sts: super::super::model::SegmentNode = serde_json::from_value(serde_json::json!({
            "nr": "00034", "tag": "STS", "status": "M", "max": 1,
            "elements": [
                {"id": "C601", "status": "R", "components": [
                    {"id": "9015", "status": "M", "codes": [{"code": "E01"}]}]},
                {"id": "C555", "status": "N", "components": [{"id": "4405", "status": "N"}]},
                {"id": "C556", "status": "R", "components": [{"id": "9013", "status": "M"}]}
            ]
        }))
        .expect("layout");
        let p = SegmentPattern::parse("STS+E01+ZG2")
            .expect("pattern")
            .anchored(std::slice::from_ref(&sts));
        assert!(p.matches(&seg("STS+E01++ZG2'")));
        assert!(!p.matches(&seg("STS+E01++ZG3'")));
        assert_eq!(
            join_wrapped_pattern("wenn SG2 AJT+A02/A03+E_05 48 vorhanden"),
            "wenn SG2 AJT+A02/A03+E_0548 vorhanden"
        );
        assert_eq!(
            join_wrapped_pattern("Wenn SG4 STS++A05/ A06/ A14 /A15 (Status) vorhanden"),
            "Wenn SG4 STS++A05/A06/A14/A15 (Status) vorhanden"
        );
    }

    #[test]
    fn segment_patterns_match_the_wire() {
        let p = SegmentPattern::parse("STS+7++xxx+xxx+E01/E03").unwrap();
        assert!(p.matches(&seg("STS+7++E01+ZW4+E03'")));
        assert!(!p.matches(&seg("STS+7++E01+ZW4'")));
        let p = SegmentPattern::parse("STS+7++xxx+ZAP").unwrap();
        assert!(p.matches(&seg("STS+7++E01+ZAP'")));
        assert!(!p.matches(&seg("STS+7++E01+ZW4'")));
        let p = SegmentPattern::parse("CCI+Z61++ZF9").unwrap();
        assert!(p.matches(&seg("CCI+Z61++ZF9'")));
        let p = SegmentPattern::parse("PIA+5+1-0?:56.5.54").unwrap();
        assert!(p.matches(&seg("PIA+5+1-0?:56.5.54'")));
        let p = SegmentPattern::parse("SG4").is_none();
        assert!(p);
    }

    #[test]
    fn voraussetzungen_parse() {
        let v = Voraussetzung::parse(
            "Wenn SG4 STS+7++xxx+xxx+E01/E03 (Transaktionsgrund befristete Anmeldung) vorhanden",
        )
        .unwrap();
        assert!(
            matches!(v, Voraussetzung::Present { scope: Scope::Group(ref g), negate: false, .. } if g == "SG4")
        );
        let v = Voraussetzung::parse(
            "Wenn in derselben SG10 das CCI+Z61++ZF9 (Kunde erfüllt …) vorhanden",
        )
        .unwrap();
        assert!(
            matches!(v, Voraussetzung::Present { scope: Scope::Group(ref g), .. } if g == "SG10")
        );
        let v = Voraussetzung::parse("Wenn SG10 QTY DE6063 mit Wert 220 vorhanden").unwrap();
        assert!(
            matches!(v, Voraussetzung::ElementValue { ref de, ref values, .. } if de == "6063" && values == &["220".to_owned()])
        );
        let v = Voraussetzung::parse("Wenn SG8 SEQ+ZH0 (Priorisierung erforderliches Produktpaket) mehr als einmal vorhanden").unwrap();
        assert!(matches!(v, Voraussetzung::Count { more_than: 1, .. }));
        let v = Voraussetzung::parse(
            "Wenn SG8 SEQ+ ZH0 (Priorisierung erforderliches Produktpaket) mehr als drei- mal vorhanden",
        )
        .unwrap();
        assert!(matches!(v, Voraussetzung::Count { more_than: 3, .. }));
        let v = Voraussetzung::parse(
            "Wenn in keinem SG8 SEQ+Z79 (Bestandteil eine Produktpakets) CCI+Z66/CAV+ZH9 (Produkteigenschaft/ Code der Produkteigenschaft) der Code 9991000002933 (Ruhende Marktlokation ausprägen) vorhanden ist.",
        )
        .unwrap();
        assert!(
            matches!(v, Voraussetzung::Present { ref patterns, negate: true, .. }
                if patterns.last().is_some_and(|p| p.elements[0][3] == Some(vec!["9991000002933".to_owned()]))),
            "{v:?}"
        );
        let v = Voraussetzung::parse(
            "Wenn SG8 SEQ+ ZH0 (Priorisierung erforderliches Produktpaket) fünfmal vorhanden",
        )
        .unwrap();
        assert!(matches!(v, Voraussetzung::Count { more_than: 4, .. }));
        let v =
            Voraussetzung::parse("Wenn kein SG6 RFF+Z47 (Verwendungszeitraum) vorhanden").unwrap();
        assert!(matches!(v, Voraussetzung::Present { negate: true, .. }));
        let v = Voraussetzung::parse("Wenn SG4 STS+E01++A06 (Status der Antwort) nicht vorhanden")
            .unwrap();
        assert!(matches!(v, Voraussetzung::Present { negate: true, .. }));
        assert!(Voraussetzung::parse("Wenn Anmeldung/Änderung befristet").is_none());
        assert!(
            Voraussetzung::parse("Hinweis: Wenn in der Anmeldung der Code ZAP vorhanden war")
                .is_none()
        );
    }

    /// The Bedingungen column wraps after a `/`, and a code list broken that
    /// way must be rejoined: parsed as an empty alternative it is refused whole,
    /// and eleven COMDIS/IFTSTA Antwortcode rules are never evaluated.
    #[test]
    fn a_code_list_the_column_wrapped_is_rejoined() {
        let v = Voraussetzung::parse("Wenn in dieser SG7 AJT DE4465 = A01/A21/A22/ A23/A90/A96")
            .expect("the wrapped list reads");
        let Voraussetzung::ElementValue { de, values, .. } = v else {
            panic!("a comparison is an element value");
        };
        assert_eq!(de, "4465");
        assert_eq!(values, ["A01", "A21", "A22", "A23", "A90", "A96"]);
        // Unwrapped, the same list reads the same way.
        let same = Voraussetzung::parse("Wenn in dieser SG7 AJT DE4465 = A01/A21/A22/A23/A90/A96");
        assert!(
            matches!(same, Some(Voraussetzung::ElementValue { ref values, .. }) if values.len() == 6)
        );
    }

    #[test]
    fn a_comparison_needs_no_spaces_around_its_operator() {
        let v = Voraussetzung::parse("Wenn in SG12 AJT DE4465=28").expect("reads");
        assert!(
            matches!(v, Voraussetzung::ElementValue { ref de, ref values, negate: false, .. }
                if de == "4465" && values == &["28".to_owned()])
        );
        // An operator is never cut in half.
        let v = Voraussetzung::parse("Wenn in diesem STS DE9013 <> A01").expect("reads");
        assert!(matches!(
            v,
            Voraussetzung::ElementValue { negate: true, .. }
        ));
    }

    /// The Meldepunkt is polymorphic and the AHB gates on which ID is in it.
    #[test]
    fn the_meldepunkts_own_question_is_the_values_shape() {
        let v = Voraussetzung::parse(
            "Wenn in LOC+172 DE3225 (Meldepunkt) die ID einer Marktlokation angegeben ist",
        )
        .expect("reads");
        let Voraussetzung::ElementShape {
            ref pattern,
            ref de,
            ref shape,
            ..
        } = v
        else {
            panic!("an ID question is an element shape, got {v:?}");
        };
        assert_eq!(de, "3225");
        assert_eq!(*shape, ValueShape::Format("950"));
        // The qualifier is part of it: a `LOC+Z16` is not the Meldepunkt.
        assert!(pattern.matches(&seg("LOC+172+41373559241'")));
        assert!(!pattern.matches(&seg("LOC+Z16+41373559241'")));
        // …and the shape is answered by the Formatbedingung registry.
        assert!(shape.holds("41373559241"));
        assert!(!shape.holds("DE0000000000000000000000000000042"));

        let v = Voraussetzung::parse(
            "Wenn in LOC+172 DE3225 (Meldepunkt) die ID einer Messlokation angegeben ist.",
        )
        .expect("reads");
        assert!(matches!(
            v,
            Voraussetzung::ElementShape {
                shape: ValueShape::Format("951"),
                ..
            }
        ));
        let v = Voraussetzung::parse(
            "Wenn in LOC+172 DE3225 (Meldepunkt) die ID einer Steuerbaren Ressource angegeben ist",
        )
        .expect("reads");
        assert!(matches!(
            v,
            Voraussetzung::ElementShape {
                shape: ValueShape::Format("961"),
                ..
            }
        ));
        // An object the mapping does not know stays unparsed rather than
        // becoming the wrong one.
        assert!(
            Voraussetzung::parse(
                "Wenn in LOC+172 DE3225 (Meldepunkt) die ID einer Tranche angegeben ist"
            )
            .is_none()
        );
    }

    /// „genau 11 Stellen" says a length and the check digit is not part of it.
    #[test]
    fn genau_n_stellen_is_a_length_and_not_an_identifier() {
        let v = Voraussetzung::parse("Wenn Wert in SG6 LOC+172 DE3225 genau 11 Stellen")
            .expect("reads");
        let Voraussetzung::ElementShape {
            ref shape, ref de, ..
        } = v
        else {
            panic!("a length is an element shape");
        };
        assert_eq!(de, "3225");
        assert_eq!(*shape, ValueShape::Length(11));
        // `41373559242` is the BDEW worked example with a wrong check digit:
        // `[950]` refuses it and „genau 11 Stellen" does not, because that is
        // what the two sentences say.
        assert!(shape.holds("41373559242"));
        assert!(!ValueShape::Format("950").holds("41373559242"));
        assert!(!shape.holds("DE0000000000000000000000000000042"));
        let v = Voraussetzung::parse("Wenn Wert in SG6 LOC+172 DE3225 genau 33 Stellen")
            .expect("reads");
        assert!(matches!(
            v,
            Voraussetzung::ElementShape {
                shape: ValueShape::Length(33),
                ..
            }
        ));
    }
}

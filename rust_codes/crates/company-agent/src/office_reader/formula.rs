//! Bounded, local arithmetic syntax shared by the workbook editor and report writer.
use super::*;
use std::sync::LazyLock;
pub(super) type Cell = (u32, u32);
#[derive(Clone, Copy)]
pub(super) struct Area {
    pub start: Cell,
    pub end: Cell,
}
pub(super) fn parse(value: &str, rows: u32, cols: u32) -> Result<Vec<Area>> {
    static TOKEN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(?:(?P<fun>SUM|AVERAGE|MIN|MAX|COUNT|ROUND|ABS)\(|(?P<ref>\$?[A-Z]{1,2}\$?[1-9][0-9]{0,3}(?::\$?[A-Z]{1,2}\$?[1-9][0-9]{0,3})?)|(?P<num>(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?)|(?P<op>[+*/(),%-])|(?P<space>\s+))").unwrap()
    });
    ensure!(
        value.len() <= 300 && value.starts_with('='),
        "invalid formula"
    );
    let mut input = &value[1..];
    let mut stack = Vec::<bool>::new();
    let mut need_operand = true;
    let mut references = Vec::new();
    while !input.is_empty() {
        let t = TOKEN.captures(input).context("unsupported formula token")?;
        input = &input[t[0].len()..];
        if t.name("space").is_some() {
            continue;
        }
        if t.name("fun").is_some() {
            ensure!(need_operand, "formula function position");
            stack.push(true);
            continue;
        }
        if let Some(v) = t.name("num") {
            let x: f64 = v.as_str().parse()?;
            ensure!(
                need_operand && x.is_finite() && x.abs() <= 1e15,
                "invalid formula number"
            );
            need_operand = false;
            continue;
        }
        if let Some(v) = t.name("ref") {
            ensure!(need_operand, "unexpected range");
            let range = v.as_str().replace('$', "");
            let (a, b) = range.split_once(':').unwrap_or((&range, &range));
            let a = position(a)?;
            let b = position(b)?;
            ensure!(
                a.0 <= b.0 && a.1 <= b.1 && b.0 <= rows && b.1 <= cols,
                "range outside worksheet"
            );
            references.push(Area { start: a, end: b });
            need_operand = false;
            continue;
        }
        match &t["op"] {
            "+" | "-" => need_operand = true,
            "*" | "/" => {
                ensure!(!need_operand, "invalid binary operator");
                need_operand = true;
            }
            "%" => ensure!(!need_operand, "invalid postfix operator"),
            "(" => {
                ensure!(need_operand, "invalid parenthesis");
                stack.push(false);
            }
            ")" => {
                ensure!(!need_operand && stack.pop().is_some(), "unbalanced formula");
            }
            "," => {
                ensure!(
                    !need_operand && stack.last() == Some(&true),
                    "invalid argument separator"
                );
                need_operand = true;
            }
            _ => anyhow::bail!("unsupported formula operator"),
        }
    }
    ensure!(!need_operand && stack.is_empty(), "incomplete formula");
    Ok(references)
}
pub(super) fn check_dependencies(
    formulas: &HashMap<Cell, String>,
    changed: &[Cell],
    dims: Cell,
) -> Result<()> {
    fn visit(
        key: Cell,
        fs: &HashMap<Cell, String>,
        dims: Cell,
        active: &mut HashSet<Cell>,
        seen: &mut HashSet<Cell>,
    ) -> Result<()> {
        if seen.contains(&key) {
            return Ok(());
        }
        ensure!(
            active.len() <= 100 && seen.len() + active.len() < 5000 && active.insert(key),
            "cyclic or oversized formula dependencies"
        );
        if let Some(f) = fs.get(&key) {
            for area in parse(f, dims.0, dims.1)? {
                ensure!(
                    (area.end.0 - area.start.0 + 1) * (area.end.1 - area.start.1 + 1) <= 5000,
                    "oversized dependency range"
                );
                for row in area.start.0..=area.end.0 {
                    for col in area.start.1..=area.end.1 {
                        visit((row, col), fs, dims, active, seen)?;
                    }
                }
            }
        }
        active.remove(&key);
        seen.insert(key);
        Ok(())
    }
    let mut seen = HashSet::new();
    let mut active = HashSet::new();
    for key in changed {
        visit(*key, formulas, dims, &mut active, &mut seen)?;
    }
    Ok(())
}

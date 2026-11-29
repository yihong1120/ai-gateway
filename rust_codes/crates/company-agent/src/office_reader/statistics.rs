//! Source-column statistics, excluding cached formula values.
use super::*;
/// Non-overlapping partial sums preserve low-order terms when large values cancel.
fn precise_sum(values: &[f64]) -> Result<f64> {
    let mut parts = Vec::<f64>::new();
    for &value in values {
        let mut x = value;
        let mut keep = 0;
        for index in 0..parts.len() {
            let mut y = parts[index];
            if x.abs() < y.abs() {
                std::mem::swap(&mut x, &mut y);
            }
            let hi = x + y;
            let lo = y - (hi - x);
            if lo != 0.0 {
                parts[keep] = lo;
                keep += 1
            }
            x = hi;
        }
        ensure!(x.is_finite(), "sum overflow");
        parts.truncate(keep);
        if x != 0.0 {
            parts.push(x)
        }
    }
    let mut high = parts.pop().unwrap_or(0.0);
    while let Some(y) = parts.pop() {
        let x = high;
        let next = high + y;
        let low = y - (next - x);
        high = next;
        if low != 0.0 {
            if parts.last().is_some_and(|v| v.signum() == low.signum()) {
                let twice = low * 2.0;
                let rounded = high + twice;
                if rounded - high == twice {
                    high = rounded;
                }
            }
            break;
        }
    }
    Ok(high)
}
pub(super) fn column(file: &Path, sheet: &str, col: u32, first: u32, last: u32) -> Result<Value> {
    ensure!(
        (1..=100).contains(&col) && first >= 1 && first <= last && last <= 10000,
        "invalid column window"
    );
    validate(File::open(file)?, "xlsx")?;
    let mut book = Xlsx::new(File::open(file)?)?;
    if !book.sheet_names().iter().any(|name| name == sheet) {
        return Ok(
            json!({"status":"sheet_not_found","requested_sheet":sheet,"available_sheets":book.sheet_names()}),
        );
    }
    let data = book.worksheet_range(sheet)?;
    let formulas = book.worksheet_formula(sheet)?;
    let (mut formula, mut blank, mut other) = (0u32, 0u32, 0u32);
    let mut values = Vec::new();
    for row in first..=last {
        let pos = (row - 1, col - 1);
        if formulas.get_value(pos).is_some_and(|f| !f.is_empty()) {
            formula += 1;
            continue;
        }
        match data.get_value(pos) {
            Some(Data::Float(v)) if v.is_finite() => values.push(*v),
            Some(Data::Int(v)) => values.push(*v as f64),
            None | Some(Data::Empty) => blank += 1,
            _ => other += 1,
        }
    }
    let sum = precise_sum(&values)?;
    Ok(
        json!({"sheet":sheet,"column":col,"start_row":first,"end_row":last,"count":values.len(),"sum":sum,"min":values.iter().copied().reduce(f64::min),"max":values.iter().copied().reduce(f64::max),"mean":(!values.is_empty()).then(||sum/(values.len() as f64)),"excluded":{"formula":formula,"blank":blank,"other":other},"notice":"分析包含隱藏列；統計僅採常數數值。排除的公式、空白及其他型別數量可見 excluded。"}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sparse_columns_and_formulas_match_constant_numeric_contract() {
        let mut book = rust_xlsxwriter::Workbook::new();
        let sheet = book.add_worksheet();
        sheet.set_name("驗收").unwrap();
        for (row, x) in [(0, 1e16), (1, 1.0), (2, -1e16)] {
            sheet.write_number(row, 1, x).unwrap();
        }
        sheet.write_boolean(3, 1, true).unwrap();
        sheet.write_formula(4, 1, "=B2").unwrap();
        sheet.write_string(5, 1, "3").unwrap();
        let file = tempfile::NamedTempFile::new().unwrap();
        book.save(file.path()).unwrap();
        let out = column(file.path(), "驗收", 2, 1, 7).unwrap();
        assert_eq!(out["sum"], 1.0);
        assert_eq!(out["count"], 3);
        assert_eq!(out["excluded"], json!({"formula":1,"blank":1,"other":2}));
    }
}

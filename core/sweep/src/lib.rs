#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Scenario and parameter-sweep runner: declarative grids instead of nested loops.
//!
//! An analysis that varies a few knobs and prints a table is usually written as
//! hand-rolled nested `for` loops with `println!` formatting baked in. This crate
//! separates the three things those loops conflate:
//!
//! - [`Axis`] — what is varied, and over which values.
//! - the evaluator — one closure from a [`Point`] (one cell of the grid) to [`Metrics`].
//! - [`Table`] — the rows that fall out, emitted as CSV or JSON records.
//!
//! ## Conventions
//! - Iteration is deterministic: axes in declaration order, values in the order
//!   given, with the **last** axis varying fastest (identical to nested loops).
//! - Evaluation is single-threaded, so the evaluator may carry mutable state.
//! - A cell whose evaluator returns `Err` is recorded in the [`ERROR_COLUMN`] and
//!   the sweep continues — the regions where things break are usually the point.
//! - Columns are derived once for the whole table, so every row has the same
//!   columns in the same order. Disagreement between rows is an error, never a
//!   silently blank cell.
//!
//! ## Quickstart
//! ```rust
//! use ank_sweep::{Axis, Metrics, Sweep};
//!
//! # fn main() -> anyhow::Result<()> {
//! let table = Sweep::new()
//!     .axis(Axis::range_u128("eth_price", 3_000, 1_800, 300)) // descending
//!     .axis(Axis::list("regime", ["calm", "stressed"]))
//!     .run(|p| {
//!         let price = p.u128("eth_price")?;
//!         let depth_usd = match p.text("regime")? {
//!             "calm" => 25_000_000.0,
//!             _ => 1_500_000.0,
//!         };
//!         Ok(Metrics::new()
//!             .with("coverage", (price * 10) as f64 / 24_000.0)
//!             .with("depth_usd", depth_usd))
//!     });
//!
//! assert_eq!(table.rows.len(), 10); // 5 prices x 2 regimes
//! assert_eq!(table.columns()?, ["eth_price", "regime", "coverage", "depth_usd"]);
//! table.to_csv_writer(std::io::stdout())?;
//! # Ok(())
//! # }
//! ```

use anyhow::{bail, Result};
use indexmap::IndexMap;
use std::fmt;

/// Column holding the evaluator's error message for cells that failed.
///
/// Present only when at least one row failed, so a clean sweep emits a clean table.
pub const ERROR_COLUMN: &str = "error";

/// One parameter or metric value.
///
/// Integers stay integers: sweeps run over e18 amounts and bps, where an f64
/// detour would quietly lose the low bits.
#[derive(Clone, Debug, PartialEq)]
pub enum ScalarValue {
    /// Unsigned 128-bit integer — e18 amounts, prices, position sizes.
    U128(u128),
    /// Unsigned 32-bit integer — bps, counts, small discrete knobs.
    U32(u32),
    /// Floating point — USD, ratios, anything already scaled to human units.
    F64(f64),
    /// Free text — regime labels, outcomes, verdicts.
    Text(String),
}

impl ScalarValue {
    /// Name of the underlying type, as used in type-mismatch messages.
    pub fn type_name(&self) -> &'static str {
        match self {
            ScalarValue::U128(_) => "u128",
            ScalarValue::U32(_) => "u32",
            ScalarValue::F64(_) => "f64",
            ScalarValue::Text(_) => "text",
        }
    }

    /// JSON form of the value.
    ///
    /// [`ScalarValue::U128`] becomes a decimal **string**: a JSON number cannot
    /// carry 128 bits without loss, and these are usually e18 amounts. Non-finite
    /// [`ScalarValue::F64`] (`NaN`, `inf`) has no JSON number form either, so it
    /// becomes the same string CSV would show.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            ScalarValue::U128(v) => serde_json::Value::String(v.to_string()),
            ScalarValue::U32(v) => serde_json::Value::from(*v),
            ScalarValue::F64(v) if v.is_finite() => serde_json::Value::from(*v),
            ScalarValue::F64(v) => serde_json::Value::String(v.to_string()),
            ScalarValue::Text(s) => serde_json::Value::String(s.clone()),
        }
    }
}

/// Text form of the value, as written to CSV.
impl fmt::Display for ScalarValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScalarValue::U128(v) => write!(f, "{v}"),
            ScalarValue::U32(v) => write!(f, "{v}"),
            ScalarValue::F64(v) => write!(f, "{v}"),
            ScalarValue::Text(s) => f.write_str(s),
        }
    }
}

impl From<u128> for ScalarValue {
    fn from(v: u128) -> Self {
        ScalarValue::U128(v)
    }
}

impl From<u32> for ScalarValue {
    fn from(v: u32) -> Self {
        ScalarValue::U32(v)
    }
}

impl From<f64> for ScalarValue {
    fn from(v: f64) -> Self {
        ScalarValue::F64(v)
    }
}

impl From<&str> for ScalarValue {
    fn from(v: &str) -> Self {
        ScalarValue::Text(v.to_string())
    }
}

impl From<String> for ScalarValue {
    fn from(v: String) -> Self {
        ScalarValue::Text(v)
    }
}

/// A named parameter varied over an explicit list of values.
#[derive(Clone, Debug, PartialEq)]
pub struct Axis {
    name: String,
    values: Vec<ScalarValue>,
}

impl Axis {
    /// Axis over an explicit list of values.
    ///
    /// Integer literals need a suffix (`[1u128, 5, 10]`), otherwise the value
    /// type is ambiguous.
    pub fn list(
        name: impl Into<String>,
        values: impl IntoIterator<Item = impl Into<ScalarValue>>,
    ) -> Self {
        Self {
            name: name.into(),
            values: values.into_iter().map(Into::into).collect(),
        }
    }

    /// Axis over `start` to `end` inclusive, stepping by `step`.
    ///
    /// `start > end` walks downwards, which is how crash sweeps read.
    ///
    /// # Panics
    /// If `step` is zero.
    ///
    /// ```rust
    /// # use ank_sweep::{Axis, ScalarValue};
    /// let a = Axis::range_u128("price", 3_000, 2_800, 100);
    /// assert_eq!(a.values(), [
    ///     ScalarValue::U128(3_000),
    ///     ScalarValue::U128(2_900),
    ///     ScalarValue::U128(2_800),
    /// ]);
    /// ```
    pub fn range_u128(name: impl Into<String>, start: u128, end: u128, step: u128) -> Self {
        let name = name.into();
        assert!(step > 0, "axis {name:?}: step must be non-zero");
        let down = start > end;
        let span = if down { start - end } else { end - start };
        let values = (0..=span / step)
            .map(|i| {
                let off = i * step;
                ScalarValue::U128(if down { start - off } else { start + off })
            })
            .collect();
        Self { name, values }
    }

    /// Axis over `start` to `end` inclusive, stepping by `step`.
    ///
    /// `start > end` walks downwards.
    ///
    /// # Panics
    /// If `step` is zero.
    pub fn range_u32(name: impl Into<String>, start: u32, end: u32, step: u32) -> Self {
        let name = name.into();
        assert!(step > 0, "axis {name:?}: step must be non-zero");
        let down = start > end;
        let span = if down { start - end } else { end - start };
        let values = (0..=span / step)
            .map(|i| {
                let off = i * step;
                ScalarValue::U32(if down { start - off } else { start + off })
            })
            .collect();
        Self { name, values }
    }

    /// Axis over `start` to `end` inclusive, stepping by `step`.
    ///
    /// Yields `floor(|end - start| / step) + 1` values, computed with a small
    /// relative tolerance so that steps like `0.1` still reach `end`. Values are
    /// `start ± i·step` rather than a running sum, so error does not accumulate.
    /// `start > end` walks downwards.
    ///
    /// # Panics
    /// If `step` is not finite and positive, or if `start`/`end` are not finite.
    pub fn range_f64(name: impl Into<String>, start: f64, end: f64, step: f64) -> Self {
        let name = name.into();
        assert!(
            step.is_finite() && step > 0.0,
            "axis {name:?}: step must be finite and positive"
        );
        assert!(
            start.is_finite() && end.is_finite(),
            "axis {name:?}: bounds must be finite"
        );
        let sign = if end < start { -1.0 } else { 1.0 };
        // Tolerance keeps 0.1-style steps from dropping the endpoint to float error.
        let count = ((end - start).abs() / step + 1e-9).floor() as usize;
        let values = (0..=count)
            .map(|i| ScalarValue::F64(start + sign * i as f64 * step))
            .collect();
        Self { name, values }
    }

    /// Name of the axis, used as its column and as the [`Point`] lookup key.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Values this axis is swept over, in iteration order.
    pub fn values(&self) -> &[ScalarValue] {
        &self.values
    }
}

/// The assignment of every axis for one cell of the grid.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Point(IndexMap<String, ScalarValue>);

impl Point {
    /// Value assigned to `axis`, or `None` if there is no such axis.
    pub fn get(&self, axis: &str) -> Option<&ScalarValue> {
        self.0.get(axis)
    }

    /// Axis assignments in declaration order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ScalarValue)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Value of a [`ScalarValue::U128`] axis.
    ///
    /// # Errors
    /// If the axis is absent or holds another type.
    pub fn u128(&self, axis: &str) -> Result<u128> {
        match self.lookup(axis)? {
            ScalarValue::U128(v) => Ok(*v),
            other => bail!("axis {axis:?} is {}, not u128", other.type_name()),
        }
    }

    /// Value of a [`ScalarValue::U32`] axis.
    ///
    /// # Errors
    /// If the axis is absent or holds another type.
    pub fn u32(&self, axis: &str) -> Result<u32> {
        match self.lookup(axis)? {
            ScalarValue::U32(v) => Ok(*v),
            other => bail!("axis {axis:?} is {}, not u32", other.type_name()),
        }
    }

    /// Value of a [`ScalarValue::F64`] axis.
    ///
    /// # Errors
    /// If the axis is absent or holds another type.
    pub fn f64(&self, axis: &str) -> Result<f64> {
        match self.lookup(axis)? {
            ScalarValue::F64(v) => Ok(*v),
            other => bail!("axis {axis:?} is {}, not f64", other.type_name()),
        }
    }

    /// Value of a [`ScalarValue::Text`] axis.
    ///
    /// # Errors
    /// If the axis is absent or holds another type.
    pub fn text(&self, axis: &str) -> Result<&str> {
        match self.lookup(axis)? {
            ScalarValue::Text(s) => Ok(s.as_str()),
            other => bail!("axis {axis:?} is {}, not text", other.type_name()),
        }
    }

    fn lookup(&self, axis: &str) -> Result<&ScalarValue> {
        match self.0.get(axis) {
            Some(v) => Ok(v),
            None => bail!(
                "no axis {axis:?} in point; axes are [{}]",
                names(self.0.keys())
            ),
        }
    }
}

/// Metrics returned by the evaluator for one cell, in insertion order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metrics(IndexMap<String, ScalarValue>);

impl Metrics {
    /// Empty metric set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a metric, consuming and returning `self` so calls chain.
    pub fn with(mut self, name: impl Into<String>, value: impl Into<ScalarValue>) -> Self {
        self.insert(name, value);
        self
    }

    /// Add a metric, replacing any previous value under `name`.
    pub fn insert(&mut self, name: impl Into<String>, value: impl Into<ScalarValue>) {
        self.0.insert(name.into(), value.into());
    }

    /// Value recorded under `name`, if any.
    pub fn get(&self, name: &str) -> Option<&ScalarValue> {
        self.0.get(name)
    }

    /// Metrics in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ScalarValue)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// One output record: the axis values for a cell plus what the evaluator returned.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// Axis assignment that produced this row.
    pub point: Point,
    /// Metrics returned by the evaluator; empty when `error` is set.
    pub metrics: Metrics,
    /// Evaluator error for this cell, if it failed.
    pub error: Option<String>,
}

impl Row {
    /// Value under `column`, whether that column is an axis or a metric.
    pub fn get(&self, column: &str) -> Option<&ScalarValue> {
        self.point.get(column).or_else(|| self.metrics.get(column))
    }
}

/// Column layout shared by every row of a [`Table`].
struct Schema {
    columns: Vec<String>,
    /// Whether the last column is [`ERROR_COLUMN`]. Tracked separately because an
    /// axis or metric may legitimately be *named* `error` when no cell failed.
    has_error: bool,
}

/// The rows produced by a sweep.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    /// Rows in evaluation order.
    pub rows: Vec<Row>,
}

impl Table {
    /// Column names, in the order they are emitted: axes, then metrics, then
    /// [`ERROR_COLUMN`] if any cell failed.
    ///
    /// # Errors
    /// If rows disagree on their axes, if two successful rows disagree on their
    /// metrics (a missing metric is an error, not a blank cell), or if a metric
    /// name collides with an axis name.
    pub fn columns(&self) -> Result<Vec<String>> {
        Ok(self.schema()?.columns)
    }

    /// Write the table as CSV, with a header row.
    ///
    /// Cells of failed rows are empty except for [`ERROR_COLUMN`]. An empty table
    /// writes nothing at all, header included — there are no columns to name.
    ///
    /// # Errors
    /// If [`Table::columns`] fails, or the writer does.
    pub fn to_csv_writer<W: std::io::Write>(&self, w: W) -> Result<()> {
        let schema = self.schema()?;
        let mut out = csv::Writer::from_writer(w);
        if !schema.columns.is_empty() {
            out.write_record(&schema.columns)?;
            for row in &self.rows {
                let record: Vec<String> = schema
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(i, col)| {
                        if schema.is_error_column(i) {
                            row.error.clone().unwrap_or_default()
                        } else {
                            row.get(col).map(ScalarValue::to_string).unwrap_or_default()
                        }
                    })
                    .collect();
                out.write_record(&record)?;
            }
        }
        out.flush()?;
        Ok(())
    }

    /// Write the table as CSV to `path`, truncating any existing file.
    ///
    /// # Errors
    /// If the file cannot be created, or [`Table::to_csv_writer`] fails.
    pub fn to_csv_path(&self, path: &str) -> Result<()> {
        self.to_csv_writer(std::fs::File::create(path)?)
    }

    /// One ordered record per row, keyed by column name.
    ///
    /// Every record carries every column; cells a row has no value for are
    /// `null`. Records keep column order, so serializing them preserves it.
    ///
    /// # Errors
    /// If [`Table::columns`] fails.
    pub fn to_json_records(&self) -> Result<Vec<JsonRecord>> {
        let schema = self.schema()?;
        Ok(self
            .rows
            .iter()
            .map(|row| {
                schema
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(i, col)| {
                        let value = if schema.is_error_column(i) {
                            row.error
                                .clone()
                                .map_or(serde_json::Value::Null, serde_json::Value::String)
                        } else {
                            row.get(col)
                                .map_or(serde_json::Value::Null, ScalarValue::to_json)
                        };
                        (col.clone(), value)
                    })
                    .collect()
            })
            .collect())
    }

    fn schema(&self) -> Result<Schema> {
        let Some(first) = self.rows.first() else {
            return Ok(Schema {
                columns: Vec::new(),
                has_error: false,
            });
        };

        let axes: Vec<String> = first.point.0.keys().cloned().collect();
        for (i, row) in self.rows.iter().enumerate() {
            if !row.point.0.keys().eq(axes.iter()) {
                bail!(
                    "row {i} has axes [{}] but row 0 has [{}]",
                    names(row.point.0.keys()),
                    names(axes.iter())
                );
            }
        }

        // Failed rows contribute no metrics, so the schema comes from the first
        // row that actually ran; every other successful row must match it.
        let mut metrics: Option<(usize, Vec<String>)> = None;
        for (i, row) in self.rows.iter().enumerate() {
            if row.error.is_some() {
                continue;
            }
            match &metrics {
                None => metrics = Some((i, row.metrics.0.keys().cloned().collect())),
                Some((first_i, expected)) => {
                    if !row.metrics.0.keys().eq(expected.iter()) {
                        bail!(
                            "row {i} has metrics [{}] but row {first_i} has [{}]",
                            names(row.metrics.0.keys()),
                            names(expected.iter())
                        );
                    }
                }
            }
        }

        let mut columns = axes;
        columns.extend(metrics.map(|(_, m)| m).unwrap_or_default());
        let has_error = self.rows.iter().any(|r| r.error.is_some());
        if has_error {
            columns.push(ERROR_COLUMN.to_string());
        }

        // A duplicate name would collapse two columns into one JSON key.
        for (i, col) in columns.iter().enumerate() {
            if columns[..i].contains(col) {
                bail!("duplicate column {col:?}: axis, metric and error names must be distinct");
            }
        }

        Ok(Schema { columns, has_error })
    }
}

impl Schema {
    fn is_error_column(&self, index: usize) -> bool {
        self.has_error && index + 1 == self.columns.len()
    }
}

/// One row of [`Table::to_json_records`]: column name to JSON value, in column order.
pub type JsonRecord = IndexMap<String, serde_json::Value>;

/// A grid of axes and the evaluator to run over it.
#[derive(Clone, Debug, Default)]
pub struct Sweep {
    axes: Vec<Axis>,
}

impl Sweep {
    /// Sweep with no axes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an axis. Axes vary in the order they are added, last one fastest.
    ///
    /// # Panics
    /// If an axis of the same name was already added — the two would share a
    /// column and one would be lost.
    pub fn axis(mut self, axis: Axis) -> Self {
        assert!(
            !self.axes.iter().any(|a| a.name == axis.name),
            "duplicate axis {:?}",
            axis.name
        );
        self.axes.push(axis);
        self
    }

    /// Axes in declaration order.
    pub fn axes(&self) -> &[Axis] {
        &self.axes
    }

    /// Number of cells in the Cartesian product.
    ///
    /// A sweep with no axes has one cell — the empty assignment — while an axis
    /// with no values leaves nothing to evaluate.
    pub fn cell_count(&self) -> usize {
        self.axes
            .iter()
            .fold(1usize, |acc, a| acc.saturating_mul(a.values.len()))
    }

    /// Evaluate every cell of the grid and collect the rows.
    ///
    /// Cells are visited with the last axis varying fastest. `eval` is called
    /// once per cell, in that order, on one thread; a cell that returns `Err`
    /// becomes a row carrying the message and the sweep continues. Panics are not
    /// caught.
    pub fn run(&self, mut eval: impl FnMut(&Point) -> Result<Metrics>) -> Table {
        let total = self.cell_count();
        let mut rows = Vec::with_capacity(total);
        let mut cursor = vec![0usize; self.axes.len()];

        for _ in 0..total {
            let point = Point(
                self.axes
                    .iter()
                    .zip(&cursor)
                    .map(|(axis, &i)| (axis.name.clone(), axis.values[i].clone()))
                    .collect(),
            );
            rows.push(match eval(&point) {
                Ok(metrics) => Row {
                    point,
                    metrics,
                    error: None,
                },
                Err(e) => Row {
                    point,
                    metrics: Metrics::new(),
                    error: Some(format!("{e:#}")),
                },
            });

            for (slot, axis) in cursor.iter_mut().zip(&self.axes).rev() {
                *slot += 1;
                if *slot < axis.values.len() {
                    break;
                }
                *slot = 0;
            }
        }

        Table { rows }
    }
}

/// Render key names for an error message.
fn names<'a>(keys: impl Iterator<Item = &'a String>) -> String {
    keys.map(String::as_str).collect::<Vec<_>>().join(", ")
}

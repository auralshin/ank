//! Behavioural tests for the sweep runner.

use ank_sweep::{Axis, Metrics, ScalarValue, Sweep, Table, ERROR_COLUMN};
use anyhow::bail;

/// Two axes shaped like a crash sweep: a price and a regime label.
fn price_regime() -> Sweep {
    Sweep::new()
        .axis(Axis::range_u128("price", 3_000, 2_800, 100))
        .axis(Axis::list("regime", ["calm", "stressed"]))
}

/// Deterministic evaluator: coverage from the price, a gas cost from the regime.
fn evaluate(p: &ank_sweep::Point) -> anyhow::Result<Metrics> {
    let price = p.u128("price")?;
    let gas_usd = match p.text("regime")? {
        "calm" => 30.0,
        _ => 400.0,
    };
    Ok(Metrics::new()
        .with("coverage_bps", (price * 10_000 / 2_400) as u32)
        .with("gas_usd", gas_usd))
}

fn cell(row: &ank_sweep::Row, column: &str) -> ScalarValue {
    row.get(column)
        .unwrap_or_else(|| panic!("no column {column:?}"))
        .clone()
}

// ------------------------------------------------------------ cartesian product

#[test]
fn the_grid_is_the_product_of_its_axes() {
    let sweep = Sweep::new()
        .axis(Axis::list("a", [1u128, 2, 3]))
        .axis(Axis::list("b", ["x", "y"]))
        .axis(Axis::range_u32("c", 0, 9, 3));
    assert_eq!(sweep.cell_count(), 3 * 2 * 4);
    assert_eq!(sweep.run(|_| Ok(Metrics::new())).rows.len(), 24);
}

#[test]
fn the_last_axis_varies_fastest() {
    let table = Sweep::new()
        .axis(Axis::list("a", [1u128, 2]))
        .axis(Axis::list("b", ["x", "y", "z"]))
        .run(|_| Ok(Metrics::new()));

    let visited: Vec<(u128, String)> = table
        .rows
        .iter()
        .map(|r| {
            (
                r.point.u128("a").unwrap(),
                r.point.text("b").unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        visited,
        [
            (1, "x".into()),
            (1, "y".into()),
            (1, "z".into()),
            (2, "x".into()),
            (2, "y".into()),
            (2, "z".into()),
        ]
    );
}

#[test]
fn the_evaluator_sees_every_cell_exactly_once_in_row_order() {
    let mut seen = Vec::new();
    let table = price_regime().run(|p| {
        seen.push((p.u128("price")?, p.text("regime")?.to_string()));
        evaluate(p)
    });
    assert_eq!(seen.len(), 6);
    assert_eq!(seen[0], (3_000, "calm".to_string()));
    assert_eq!(seen[5], (2_800, "stressed".to_string()));
    assert_eq!(table.rows.len(), 6);
}

#[test]
fn a_single_axis_sweep_yields_one_row_per_value() {
    let table = Sweep::new()
        .axis(Axis::range_u128("size", 1, 4, 1))
        .run(|p| Ok(Metrics::new().with("debt", p.u128("size")? * 24_000)));

    assert_eq!(table.rows.len(), 4);
    assert_eq!(table.columns().unwrap(), ["size", "debt"]);
    assert_eq!(cell(&table.rows[3], "debt"), ScalarValue::U128(96_000));
}

// ---------------------------------------------------------------------- axes

#[test]
fn ranges_walk_downwards_when_the_start_is_above_the_end() {
    let axis = Axis::range_u128("price", 3_000, 1_800, 300);
    let values: Vec<u128> = axis
        .values()
        .iter()
        .map(|v| match v {
            ScalarValue::U128(x) => *x,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(values, [3_000, 2_700, 2_400, 2_100, 1_800]);
}

#[test]
fn a_range_that_does_not_land_on_the_end_stops_short_of_it() {
    // 0, 3, 6, 9 — 10 is out of reach in one more step.
    assert_eq!(Axis::range_u32("bps", 0, 10, 3).values().len(), 4);
}

#[test]
fn a_float_range_reaches_its_endpoint_despite_step_error() {
    let axis = Axis::range_f64("depth", 0.0, 1.0, 0.1);
    assert_eq!(axis.values().len(), 11);
    match axis.values().last().unwrap() {
        ScalarValue::F64(x) => assert!((x - 1.0).abs() < 1e-9, "last value was {x}"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
#[should_panic(expected = "step must be non-zero")]
fn a_zero_step_is_rejected() {
    Axis::range_u128("price", 1, 10, 0);
}

#[test]
#[should_panic(expected = "duplicate axis")]
fn two_axes_may_not_share_a_name() {
    Sweep::new()
        .axis(Axis::list("price", [1u128]))
        .axis(Axis::list("price", [2u128]));
}

// --------------------------------------------------------------- empty sweeps

#[test]
fn an_axis_with_no_values_leaves_nothing_to_evaluate() {
    let mut calls = 0;
    let table = Sweep::new()
        .axis(Axis::list("price", Vec::<u128>::new()))
        .axis(Axis::list("regime", ["calm", "stressed"]))
        .run(|_| {
            calls += 1;
            Ok(Metrics::new())
        });

    assert_eq!(calls, 0);
    assert!(table.rows.is_empty());
    assert!(table.columns().unwrap().is_empty());
}

#[test]
fn an_empty_table_emits_neither_header_nor_records() {
    let table = Table::default();
    let mut csv = Vec::new();
    table.to_csv_writer(&mut csv).unwrap();
    assert_eq!(csv, b"");
    assert!(table.to_json_records().unwrap().is_empty());
}

#[test]
fn a_sweep_with_no_axes_is_a_single_empty_cell() {
    let table = Sweep::new().run(|p| {
        assert_eq!(p.iter().count(), 0);
        Ok(Metrics::new().with("k", 1u32))
    });
    assert_eq!(table.rows.len(), 1);
    assert_eq!(table.columns().unwrap(), ["k"]);
}

// ------------------------------------------------------------- column stability

#[test]
fn columns_are_axes_then_metrics_in_declaration_order() {
    let table = price_regime().run(evaluate);
    assert_eq!(
        table.columns().unwrap(),
        ["price", "regime", "coverage_bps", "gas_usd"]
    );
}

#[test]
fn every_row_carries_the_same_columns() {
    let table = price_regime().run(evaluate);
    let columns = table.columns().unwrap();
    for record in table.to_json_records().unwrap() {
        assert_eq!(record.keys().cloned().collect::<Vec<_>>(), columns);
    }
}

#[test]
fn a_clean_sweep_has_no_error_column() {
    let table = price_regime().run(evaluate);
    assert!(!table.columns().unwrap().contains(&ERROR_COLUMN.to_string()));
}

#[test]
fn a_metric_missing_from_one_row_is_an_error() {
    let table = Sweep::new().axis(Axis::list("size", [1u128, 2])).run(|p| {
        let size = p.u128("size")?;
        let m = Metrics::new().with("debt", size * 24_000);
        // Second cell quietly drops a metric the first one reported.
        Ok(if size == 1 {
            m.with("bonus_bps", 1_000u32)
        } else {
            m
        })
    });

    let err = table.columns().unwrap_err().to_string();
    assert!(err.contains("row 1 has metrics [debt]"), "{err}");
    assert!(err.contains("row 0 has [debt, bonus_bps]"), "{err}");
    assert!(table.to_csv_writer(Vec::new()).is_err());
    assert!(table.to_json_records().is_err());
}

#[test]
fn a_metric_may_not_shadow_an_axis() {
    let table = Sweep::new()
        .axis(Axis::list("price", [1u128]))
        .run(|_| Ok(Metrics::new().with("price", 2u128)));

    let err = table.columns().unwrap_err().to_string();
    assert!(err.contains("duplicate column \"price\""), "{err}");
}

// -------------------------------------------------------------- failing cells

#[test]
fn a_failing_cell_is_recorded_and_the_sweep_continues() {
    let table = price_regime().run(|p| {
        if p.u128("price")? == 2_900 {
            bail!("no liquidator at {}", p.text("regime")?);
        }
        evaluate(p)
    });

    assert_eq!(table.rows.len(), 6, "every cell still produced a row");
    let failed: Vec<&ank_sweep::Row> = table.rows.iter().filter(|r| r.error.is_some()).collect();
    assert_eq!(failed.len(), 2);
    assert_eq!(failed[0].error.as_deref(), Some("no liquidator at calm"));
    assert!(failed[0].metrics.iter().next().is_none());

    // Surviving cells keep their metrics, and the error column joins the schema.
    assert_eq!(
        table.columns().unwrap(),
        ["price", "regime", "coverage_bps", "gas_usd", ERROR_COLUMN]
    );
    assert_eq!(cell(&table.rows[0], "gas_usd"), ScalarValue::F64(30.0));
}

#[test]
fn a_missing_or_mistyped_axis_fails_only_its_own_cell() {
    let table = price_regime().run(|p| {
        p.u32("price")?;
        p.f64("nope")?;
        Ok(Metrics::new())
    });

    assert_eq!(table.rows.len(), 6);
    let err = table.rows[0].error.clone().unwrap();
    assert_eq!(err, "axis \"price\" is u128, not u32");

    let missing = price_regime().run(|p| {
        p.f64("nope")?;
        Ok(Metrics::new())
    });
    assert_eq!(
        missing.rows[0].error.as_deref(),
        Some("no axis \"nope\" in point; axes are [price, regime]")
    );
}

#[test]
fn a_sweep_where_every_cell_fails_still_has_axis_columns() {
    let table = price_regime().run(|_| bail!("boom"));
    assert_eq!(table.columns().unwrap(), ["price", "regime", ERROR_COLUMN]);
    let records = table.to_json_records().unwrap();
    assert_eq!(records[0][ERROR_COLUMN], serde_json::json!("boom"));
}

// ------------------------------------------------------------------- csv i/o

#[test]
fn csv_round_trips_through_a_writer() {
    let table = price_regime().run(|p| {
        if p.u128("price")? == 2_900 {
            bail!("unprofitable");
        }
        evaluate(p)
    });

    let mut buf = Vec::new();
    table.to_csv_writer(&mut buf).unwrap();

    let mut reader = csv::Reader::from_reader(buf.as_slice());
    let columns = table.columns().unwrap();
    assert_eq!(
        reader.headers().unwrap().iter().collect::<Vec<_>>(),
        columns
    );

    let records: Vec<csv::StringRecord> = reader.records().map(Result::unwrap).collect();
    assert_eq!(records.len(), table.rows.len());
    for (record, row) in records.iter().zip(&table.rows) {
        for (i, column) in columns.iter().enumerate() {
            let expected = if column == ERROR_COLUMN {
                row.error.clone().unwrap_or_default()
            } else {
                row.get(column).map(|v| v.to_string()).unwrap_or_default()
            };
            assert_eq!(record[i], expected, "column {column} of {row:?}");
        }
    }

    // Failed cells leave their metric cells empty, not misaligned.
    assert_eq!(&records[2][2], "");
    assert_eq!(&records[2][4], "unprofitable");
    assert_eq!(&records[0][4], "");
}

#[test]
fn csv_writes_to_a_path() {
    let path = std::env::temp_dir().join(format!("ank-sweep-{}.csv", std::process::id()));
    let path = path.to_str().unwrap();

    let table = price_regime().run(evaluate);
    table.to_csv_path(path).unwrap();

    let written = std::fs::read_to_string(path).unwrap();
    std::fs::remove_file(path).unwrap();

    let mut lines = written.lines();
    assert_eq!(lines.next().unwrap(), "price,regime,coverage_bps,gas_usd");
    assert_eq!(lines.next().unwrap(), "3000,calm,12500,30");
    assert_eq!(lines.count(), 5);
}

// ------------------------------------------------------------------ json i/o

#[test]
fn json_records_carry_one_object_per_row_in_column_order() {
    let table = price_regime().run(evaluate);
    let records = table.to_json_records().unwrap();

    assert_eq!(records.len(), 6);
    assert_eq!(
        records[0].keys().cloned().collect::<Vec<_>>(),
        ["price", "regime", "coverage_bps", "gas_usd"]
    );
    // u128 goes out as a string: a JSON number cannot hold 128 bits.
    assert_eq!(records[0]["price"], serde_json::json!("3000"));
    assert_eq!(records[0]["regime"], serde_json::json!("calm"));
    assert_eq!(records[0]["coverage_bps"], serde_json::json!(12_500));
    assert_eq!(records[0]["gas_usd"], serde_json::json!(30.0));

    // Serializing keeps that order.
    let json = serde_json::to_string(&records[0]).unwrap();
    assert_eq!(
        json,
        r#"{"price":"3000","regime":"calm","coverage_bps":12500,"gas_usd":30.0}"#
    );
}

#[test]
fn failed_rows_have_null_metrics_and_a_message() {
    let table = price_regime().run(|p| {
        if p.text("regime")? == "stressed" {
            bail!("depth gone");
        }
        evaluate(p)
    });
    let records = table.to_json_records().unwrap();

    assert_eq!(records[0][ERROR_COLUMN], serde_json::Value::Null);
    assert_eq!(records[1]["coverage_bps"], serde_json::Value::Null);
    assert_eq!(records[1][ERROR_COLUMN], serde_json::json!("depth gone"));
}

#[test]
fn non_finite_floats_survive_both_encodings() {
    let table = Sweep::new()
        .axis(Axis::list("depth", [f64::INFINITY, 1_500_000.0]))
        .run(|p| Ok(Metrics::new().with("depth_echo", p.f64("depth")?)));

    assert_eq!(
        table.to_json_records().unwrap()[0]["depth"],
        serde_json::json!("inf")
    );
    let mut buf = Vec::new();
    table.to_csv_writer(&mut buf).unwrap();
    assert!(String::from_utf8(buf).unwrap().contains("inf,inf"));
}

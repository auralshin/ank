//! CSV price source for the repo's `<root>/prices/<asset>_consolidated.csv` layout.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::bar::RawBar;
use crate::series::{Series, TimeRange};
use crate::source::PriceSource;

/// Subdirectory of the data root holding per-asset price files.
const PRICES_SUBDIR: &str = "prices";
/// Suffix shared by every per-asset price file.
const FILE_SUFFIX: &str = "_consolidated.csv";

/// Reads OHLCV history from the on-disk layout the repo already ships.
///
/// Given a data root, prices for `ETH` are read from
/// `<root>/prices/eth_consolidated.csv` with header
/// `timestamp,open,high,low,close,volume` — the same layout and schema the
/// bundled seed dataset uses, so `CsvPriceSource::new("apps/api/data")` works
/// against it unmodified, and `scripts/fetch_prices.py` writes real history
/// into the same shape.
///
/// Normalisations applied on load (see [`Series::from_bars`] and
/// [`RawBar::normalize`]): millisecond timestamps are converted to seconds,
/// rows are sorted by timestamp, and repeated timestamps collapse to the last
/// row in file order.
///
/// Errors, rather than quiet fallbacks, for: a missing file, a file with no
/// data rows, a malformed row, and a row that fails [`RawBar::normalize`].
#[derive(Clone, Debug)]
pub struct CsvPriceSource {
    root: PathBuf,
}

impl CsvPriceSource {
    /// Point at a data root — the directory *containing* `prices/`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The data root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path this source would read for `symbol`.
    ///
    /// Filenames are lower-case; the symbol is case-insensitive.
    pub fn path_for(&self, symbol: &str) -> PathBuf {
        self.root
            .join(PRICES_SUBDIR)
            .join(format!("{}{FILE_SUFFIX}", symbol.to_lowercase()))
    }

    /// Load the complete history for `symbol`.
    pub fn load(&self, symbol: &str) -> Result<Series> {
        let path = self.path_for(symbol);
        if !path.exists() {
            bail!("no price file for {symbol}: {}", path.display());
        }

        let mut rdr =
            csv::Reader::from_path(&path).with_context(|| format!("opening {}", path.display()))?;
        let mut raw: Vec<RawBar> = Vec::new();
        for (i, rec) in rdr.deserialize::<RawBar>().enumerate() {
            // +2: one for the header row, one for 1-based line numbering.
            raw.push(rec.with_context(|| format!("{}: line {}", path.display(), i + 2))?);
        }

        if raw.is_empty() {
            bail!("no data rows in {}", path.display());
        }
        Series::from_raw(symbol.to_uppercase(), &raw)
            .with_context(|| format!("loading {}", path.display()))
    }
}

impl PriceSource for CsvPriceSource {
    fn symbols(&self) -> Result<Vec<String>> {
        let dir = self.root.join(PRICES_SUBDIR);
        let entries =
            std::fs::read_dir(&dir).with_context(|| format!("listing {}", dir.display()))?;

        let mut out = Vec::new();
        for entry in entries {
            let name = entry
                .with_context(|| format!("listing {}", dir.display()))?
                .file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(sym) = name.strip_suffix(FILE_SUFFIX) {
                out.push(sym.to_uppercase());
            }
        }
        // Directory order is filesystem-dependent; callers get a stable list.
        out.sort();
        Ok(out)
    }

    fn series(&self, symbol: &str, range: TimeRange) -> Result<Series> {
        Ok(self.load(symbol)?.subset(range))
    }
}

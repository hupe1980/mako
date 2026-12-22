//! Offline first issue of one pool's ESS schedule. The release order is part of the revision.

use std::{collections::HashSet, io::Write, path::PathBuf};

use anyhow::{Context, ensure};
use entsoe::{
    Resolution,
    jiff::Timestamp,
    schedule::{Flow, Quantity, ScheduleMessage, Series, delivery_window},
};
use rubo4e::identifiers::{BilanzierungsgebietId, BilanzkreisId, EicCode, MarktpartnerId};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, clap::Parser)]
pub(super) struct Args {
    /// JSON from Flexpool's GET /api/v1/book/day-ahead/nomination.
    nomination: PathBuf,
    /// Authenticated JSON from Flexpool's GET /api/v1/book/day-ahead/replay.
    #[arg(long)]
    replay: PathBuf,
    /// Exact pool identifier.
    #[arg(long)]
    pool: String,
    /// Approved nomination revision (sha256:…).
    #[arg(long)]
    revision: String,
    /// ESS MessageIdentification for the first issue.
    #[arg(long)]
    message_id: String,
    /// Fixed issue timestamp with UTC offset.
    #[arg(long)]
    created_at: Timestamp,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    digest: String,
    at: String,
}

// The replay also reports the current portfolio. Only the recorded routes
// govern this release, even when today's portfolio differs.
#[derive(Deserialize)]
struct Replay {
    seq: u64,
    differences: Vec<String>,
    day: String,
    at: String,
    identical: bool,
    digest_recorded: String,
    digest_recomputed: String,
    routes_recorded: String,
    intraday: Vec<AuctionReplay>,
}

#[derive(Deserialize)]
struct AuctionReplay {
    auction: String,
    seq: u64,
    digest_recorded: String,
    identical: bool,
    problem: Option<String>,
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Nomination {
    day: String,
    start_utc: String,
    end_utc: String,
    resolution: String,
    quarters: u16,
    revision: String,
    release: Release,
    pools: Vec<Pool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pool {
    pool: String,
    #[serde(rename = "name")]
    _name: String,
    route: Option<Route>,
    sell_kw: Vec<u64>,
    buy_kw: Vec<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    sender: BilanzkreisId,
    balance_group: BilanzkreisId,
    counterparty: BilanzkreisId,
    control_area: BilanzierungsgebietId,
    tso: EicCode,
    tso_mp_id: MarktpartnerId,
    submitter: Option<MarktpartnerId>,
}

impl Nomination {
    // Flexpool's nomination_revision hashes every pool, including those without a route.
    #[must_use = "the file must match the approved nomination"]
    fn verify(&self, approved: &str, replay: &Replay) -> anyhow::Result<()> {
        ensure!(
            self.revision == approved,
            "nomination revision differs from approval"
        );
        ensure!(
            replay.day == self.day
                && replay.at.parse::<Timestamp>()? == self.release.at.parse::<Timestamp>()?,
            "replay belongs to a different delivery day or release"
        );
        ensure!(
            replay.identical
                && replay.digest_recorded == self.release.digest
                && replay.digest_recomputed == self.release.digest
                && replay.differences.is_empty()
                && valid_digest(&self.release.digest),
            "day-ahead replay does not confirm the released orders"
        );
        // Each auction builds on the position left by the preceding releases.
        let mut previous = ("", replay.seq);
        for entry in &replay.intraday {
            let auction = entry.auction.as_str();
            ensure!(
                matches!(auction, "ida1" | "ida2" | "ida3")
                    && auction > previous.0
                    && entry.seq > previous.1,
                "invalid intraday auction or journal order"
            );
            ensure!(
                entry.identical && entry.problem.is_none() && valid_digest(&entry.digest_recorded),
                "intraday replay does not confirm {auction}"
            );
            previous = (auction, entry.seq);
        }
        let mut routes = Sha256::new();
        let mut hash = Sha256::new();
        hash.update(format!("{}|{}\n", self.day, self.quarters));
        let mut seen = HashSet::new();
        for p in &self.pools {
            ensure!(
                !p.pool.is_empty() && !p.pool.contains(['|', '\r', '\n']) && seen.insert(&p.pool),
                "invalid or duplicate pool ID"
            );
            let route = if let Some(r) = &p.route {
                ensure!(
                    r.sender == r.balance_group,
                    "sender differs from balance_group"
                );
                ensure!(
                    r.submitter.as_ref() != Some(&r.tso_mp_id),
                    "submitter is the recipient"
                );
                format!(
                    "{}|{}|{}|{}|{}|{}",
                    r.balance_group,
                    r.counterparty,
                    r.control_area,
                    r.tso,
                    r.tso_mp_id,
                    r.submitter.as_ref().map_or("-", |id| id.as_ref())
                )
            } else {
                "-".to_owned()
            };
            let line = format!("{}|{route}", p.pool);
            routes.update(&line);
            routes.update("\n");
            hash.update(line);
            for values in [&p.sell_kw, &p.buy_kw] {
                ensure!(
                    values.len() == usize::from(self.quarters),
                    "incomplete series for {}",
                    p.pool
                );
                for (i, kw) in values.iter().enumerate() {
                    hash.update(if i == 0 { "|" } else { "," });
                    hash.update(kw.to_string());
                }
            }
            ensure!(
                p.sell_kw
                    .iter()
                    .zip(&p.buy_kw)
                    .all(|(&sell, &buy)| sell == 0 || buy == 0),
                "both directions scheduled in one pool quarter"
            );
            hash.update("\n");
        }
        ensure!(
            hex::encode(routes.finalize()) == replay.routes_recorded,
            "routes differ from the frozen release"
        );
        ensure!(
            format!("sha256:{}", hex::encode(hash.finalize())) == approved,
            "nomination digest mismatch"
        );
        Ok(())
    }

    #[must_use = "only a complete and verified nomination can produce a schedule"]
    fn schedule(&self, args: &Args) -> anyhow::Result<ScheduleMessage> {
        let day = self.day.parse()?;
        let window = delivery_window(day)?;
        ensure!(
            self.resolution == "PT15M"
                && Resolution::PT15M.count(window) == Some(self.quarters.into())
                && self.start_utc.parse::<Timestamp>()? == window.start()
                && self.end_utc.parse::<Timestamp>()? == window.end(),
            "expected the full Berlin delivery day at PT15M"
        );
        let replay: Replay =
            serde_json::from_slice(&std::fs::read(&args.replay).context("read Flexpool replay")?)
                .context("expected release replay with recomputed orders and recorded routes")?;
        self.verify(&args.revision, &replay)?;
        let p = self
            .pools
            .iter()
            .find(|p| p.pool == args.pool)
            .context("unknown pool")?;
        let r = p.route.as_ref().context("pool has no frozen route")?;
        let counterparty = r.counterparty.as_ref().parse()?;
        let mut series = Vec::new();
        for (id, flow, values) in [
            ("Sale", Flow::Sale { to: counterparty }, &p.sell_kw),
            ("Purchase", Flow::Purchase { from: counterparty }, &p.buy_kw),
        ] {
            series.push(Series {
                id: id.into(),
                revision: 1,
                flow,
                quantities: values
                    .iter()
                    .copied()
                    .map(Quantity::from_kw)
                    .collect::<Result<_, _>>()?,
            });
        }
        Ok(ScheduleMessage {
            id: args.message_id.clone(),
            revision: 1,
            sender: r.sender.as_ref().parse()?,
            receiver: r.tso.as_ref().parse()?,
            area: r.control_area.as_ref().parse()?,
            day,
            created_at: args.created_at,
            series,
        })
    }
}

#[must_use = "report invalid nominations and failed output"]
pub(super) fn render(args: &Args) -> anyhow::Result<()> {
    let nomination: Nomination = serde_json::from_slice(&std::fs::read(&args.nomination)?)?;
    let xml = nomination.schedule(args)?.to_xml()?;
    std::io::stdout().lock().write_all(xml.as_bytes())?;
    Ok(())
}

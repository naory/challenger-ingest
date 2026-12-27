# Explorer tab

Written 2026-12-27. Status: design, not built.

## Intent

A seventh dashboard tab, **Explorer**, that shows the ledger one ledger at a time, in the manner of
<https://livenet.xrpl.org/> but better looking. Each ledger is a card in a carousel. A card shows
what the ledger's transactions were, by type, and how much value moved in it through payments and
trades, both as numbers and as a picture.

The other tabs answer "what happened over the last hour". This one answers "what is in this
ledger", live as ledgers arrive and for any recent ledger the user steps back to.

## Goals

- A carousel of ledger cards, newest on the left end the user starts at, new ledgers arriving live.
- Per card: ledger number, age, transaction count, failed count, one tile per transaction coloured
  by type (failed ones hollow), counts by type, and value paid and traded in XRP and RLUSD with a
  small bar for each.
- Stepping back and forward through ledgers, and jumping to a ledger by number.
- Missing ledgers are visible as such, never silently skipped.
- It looks polished: this tab should be the best looking one in the dashboard.

## Non-goals

- No transaction detail page, account page or search by hash or account.
- No history beyond what `ingest.sqlite` still holds per transaction (see Constraints).
- No new stage, no new database, no schema change.
- No restyling of the other tabs.

## Anti-goals

- A card that shows numbers the stored data does not support. If a ledger's transaction rows are
  gone or partial, the card says so; it does not draw a guessed breakdown.
- Anything that makes the dashboard contact a public server.

## Constraints

- **Per-transaction rows are pruned.** With `--keep-days N` the process stage deletes `txs` rows
  older than N days (`ingest_process::db::prune`); the `ledgers` row and its `tx_count` stay. With
  `--types`, only some types get a `txs` row at all. So for any ledger the endpoint must compare
  the rows it finds with `ledgers.tx_count` and report whether the breakdown is complete.
- **Value is priced in XRP and RLUSD only.** `value.sqlite`'s `ledgers` table has, per ledger,
  `paid_xrp_drops`, `paid_rlusd`, `paid_unpriced`, `traded_xrp_drops`, `traded_rlusd`,
  `traded_unpriced`. The value stage can be off (`--no-value`) or behind process; then a card has
  no value part yet.
- **Backfilled ledgers are in `ingest.sqlite` only.** The log keeps the gap, so the value stage
  never sees them: such a card has types but no value.
- **Bundle budget:** first-load JS must stay at or under 90 KB gzip (`pnpm size`; 49 KB today).
- The page is Preact with signals, plain CSS with the tokens in `web/src/tokens.css`, no chart
  library. Motion must respect the existing reduced-motion switch (`web/src/motion.ts`).
- Type colours must come from `web/src/activity/palette.ts`, which was validated for contrast and
  colour-vision deficiency. It has five colours and "Other".

## Approaches

1. **Read at request time from what is stored (chosen).** A new endpoint groups the existing `txs`
   rows by ledger and joins the per-ledger totals from `value.sqlite`. Nothing new is written.
   History reaches as far as `txs` does. Tiles can be real transactions, in ledger order.
2. **Store a per-ledger summary** in the process stage, never pruned. Reaches all history, at the
   cost of a schema change, a rebuild for existing databases, and tiles that are counts only.
3. **A new stage with its own database.** Duplicates what process holds.

The owner picked 1: the data can be constructed from what is already stored, by ledger number.
If older ledgers are ever wanted, the log still has every ledger's raw transactions and could be
decoded on demand; that is not part of this work.

## What was decided

- The card is option B in [the mockup](2026-12-27-explorer-tab-mockup.html) (open the file in a
  browser; A and C were not chosen). Follow its proportions, tile size and spacing. It is a grid of small square tiles, one per transaction, coloured by type,
  failed transactions drawn hollow (outline only), then the counts by type as a legend, then
  Paid and Traded, each with a thin bar, the XRP amount, and the RLUSD amount under it.
- The newest card is marked live (teal dot, soft glow). Cards carry the ledger number in the
  monospace face and the age ("12 s ago").
- Reading from stored data, as above.

## The endpoint

`GET /api/explorer?before=<seq>&limit=<n>`, in a new `crates/ingest-dash/src/explorer.rs`, wired in
`http.rs` like the other tabs.

- Without `before`, the newest `limit` ledgers; with it, the `limit` ledgers below that number.
  `limit` defaults to 12 and is capped at 48.
- Ledger numbers in the reply are contiguous. A number that is in `gaps`, or in neither table, is
  returned as `{"seq": n, "gap": true}`.
- For a ledger: `seq`, `close_time`, `tx_count`, `complete` (whether the `txs` rows found number
  `tx_count`), `types` (a list of `{type, ok, failed}`, most frequent first), `tiles`, and `value`
  (`null`, or the six value columns with XRP in drops).
- `tiles` is the ledger's transactions in `tx_index` order, each as a type index into `types` and
  a result class (`tes`, `tec`, other). The builder may encode it compactly (for example one short
  string per ledger); hashes are not sent.
- "Failed" means the result is not `tesSUCCESS`, the same split `minute_by_type.result_class` uses.
- `value` also carries `usd`: the ledger's paid and traded amounts as one dollar figure each, XRP
  at the price `/api/value` uses for its own totals (`usd()` in `value.rs`) and RLUSD at 1. It is
  `null` when there is no price. (My call, following the Value tab.)
- Each ledger carries `source` (`light` or `backfill`), so the card can say why value is missing.
- The range is the recorded one: from the first row in `ledgers` (`oldest` in the reply) to
  `newest`. Numbers outside it are never returned, and `before` is clamped into it. Inside the
  range, a number in `gaps` or in neither table is a gap. (My call.)
- A missing `value.sqlite` gives `value: null` everywhere and a top-level `value_running: false`,
  in the manner of the other side-database endpoints.
- The reply also carries `newest` and `oldest_with_txs`, so the page knows where the carousel ends.

## The page

- `web/src/explorer/`: `ExplorerTab.tsx`, a store with its own polling in the pattern of
  `route/store.ts`, CSS, and tests. `Tab` in `store.ts` and `TABS` in `app.tsx` gain `explorer`.
  The time-window control is hidden on this tab, as it is on Events.
- **Live:** the existing `/api/events` `ledger` event tells the page a ledger closed. The tab then
  fetches the newest page and slides the new card in. If the user has stepped back, the view
  stays where it is and a "N new" chip offers to return to the newest.
- **Navigation:** there is no selected card, only a position in the strip, as in the mockup.
  Previous and next buttons and the Left and Right arrow keys (when the carousel has focus; the
  tab strip already uses the arrows when it has focus) move by one card; drag or swipe on touch
  moves freely. The strip runs from `newest` back to `oldest`; ledgers older than
  `oldest_with_txs` show as count-only cards. A small "go to ledger" number field puts that
  ledger at the leading edge; a number outside the range goes to the nearest end and says so.
  The leading card's number is in the URL hash as `#explorer/<seq>` (plain `#explorer` means
  newest), so a view can be shared and reloaded; `tabFromHash` in `store.ts` must accept both.
  (My calls.)
- **Type colours:** the five most frequent types across the cards on screen get the palette's five
  colours, the rest are "Other". The order is stable while the user stays on a page of cards, so a
  type does not change colour between neighbouring cards.
- **Hover or focus on a tile** names its type and result. Hover on a legend entry dims the other
  types' tiles on that card.
- **Bars:** one bar for Paid and one for Traded. Its length is the dollar figure (`usd`) on a log
  scale shared by the cards on screen, since amounts span five orders of magnitude. The XRP and
  RLUSD amounts are always written out beside it, as in the mockup. With no price the bar is
  drawn from the XRP amount alone and marked as such. Unpriced payments or trades show as a
  small "+N unpriced" note under the amounts, only when N is not zero.
- **States:** a gap card is hatched and says "not recorded"; an incomplete card shows the count
  and "breakdown no longer stored" in place of tiles; a card without value shows a dash and why
  (value stage off, not caught up, or backfilled).
- **Looking good:** generous spacing, the monospace face for all numbers, cards that ease in from
  the side, tiles that fade in in order on the newest card only, and no motion at all with
  reduced motion on. Large ledgers (several hundred transactions) must still fit the card: tiles
  shrink in steps, never scroll.

## Left to the builder

- The compact encoding of `tiles`, the SQL, and whether one or two queries serve a page.
- Card width, how many cards show at each screen width, and the exact easing.
- The wording of the small labels and empty states, in the plain style of the other tabs.
- Test split, following the existing pattern: Rust tests on the endpoint against a temporary
  database (gaps, pruned ledgers, `--types`, missing value database, paging), and page tests with
  a fixture in `web/src/__fixtures__`, including the contract test.
- `docs/dashboard.md` gets a paragraph on the tab and the endpoint; the README's tab table gets a
  row.

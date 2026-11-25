use super::{
    cell::Cell,
    seed::{Seed, SeedType},
    template::Template,
    TileId, WFCError,
};
use expl_hexgrid::{Grid, GridLayout, HexCoord};
use fixedbitset::FixedBitSet;
use rand::Rng;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap},
    hash::Hash,
};

/// Multiplier for the default collapse budget: `DEFAULT_BUDGET_FACTOR` x cell count.
pub const DEFAULT_BUDGET_FACTOR: usize = 100;

/// Run statistics for a generator, readable by the caller.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Statistics {
    /// Calls to `step` that did work.
    pub steps: usize,
    /// Collapse events (cells collapsed, including ones later undone).
    pub collapses: usize,
    /// History entries popped, by `rewind` or skipped by a backjump.
    pub rewinds: usize,
    /// Most collapses undone by one uninterrupted sequence of rewinds.
    pub max_backtrack_depth: usize,
    /// Failures to select on a cell that is neither the cell just restored by
    /// rewind nor a neighbour of the last collapse.
    pub stale_failures: usize,
    /// Backjumps that skipped at least one history entry.
    pub jumps: usize,
    /// History entries skipped by backjumps, in total.
    pub skipped: usize,
    /// Most history entries skipped by one backjump.
    pub max_skip: usize,
}

/// A collapse as it happened, logged by the opt-in recorder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CollapseEvent {
    pub coord: HexCoord,
    pub tile: TileId,
    /// Propagation finished without leaving a neighbour with no alternatives.
    pub completed: bool,
    /// Pending cells after propagation, only recorded when `completed` and the
    /// recorder was asked for snapshots.
    pub pending: Option<BTreeMap<HexCoord, usize>>,
}

struct Recorder {
    with_pending: bool,
    events: Vec<CollapseEvent>,
}

/// Generator is the state of the iterative process for generating a map using WFC
pub struct Generator<'a, Layout: GridLayout, Item> {
    pub template: &'a Template<Item>,
    pub grid: Grid<Layout, Cell>,
    pub collapsed: Vec<(HexCoord, TileId, Vec<TileId>)>, // Coordinate, selected tile, rejected tiles
    pub pending: HashMap<HexCoord, usize>,
    pub rejected: Option<Vec<TileId>>,
    next: Option<HexCoord>,
    /// The uncollapsed cell whose rejected tiles are masked out of its domain: the cell in
    /// `next` that `rejected` refers to after a rewind (D13).
    masked: Option<HexCoord>,
    /// Per history entry, the earlier cells blamed for its rejected tiles (the induced parents
    /// of graph-based backjumping, D7). Kept alongside `collapsed`.
    induced: Vec<Vec<HexCoord>>,
    /// Induced parents of the cell in `next` after a rewind, carried like `rejected`.
    pending_induced: Vec<HexCoord>,
    /// History index of every collapsed cell.
    depth: HashMap<HexCoord, usize>,
    stats: Statistics,
    backtrack_run: usize,
    budget: usize,
    last_restored: Option<HexCoord>,
    last_collapsed: Option<HexCoord>,
    recorder: Option<Recorder>,
    rand: rand_xoshiro::Xoshiro256PlusPlus,
}

impl<'a, Layout, Item> Generator<'a, Layout, Item>
where
    Layout: GridLayout,
    Item: Copy + PartialEq + Ord + Hash,
{
    pub fn new_with_layout(template: &'a Template<Item>, layout: Layout) -> Self
    where
        Layout: Into<SeedType>,
    {
        Self::from_layout(template, layout, Seed::new(layout.into()))
    }

    pub fn new_with_seed(template: &'a Template<Item>, seed: Seed) -> Result<Self, WFCError>
    where
        Layout: TryFrom<SeedType> + TryFrom<SeedType>,
        WFCError: From<<Layout as TryFrom<SeedType>>::Error>,
    {
        let layout: Layout = seed.seed_type.try_into()?;
        Ok(Self::from_layout(template, layout, seed))
    }

    fn from_layout(template: &'a Template<Item>, layout: Layout, seed: Seed) -> Self {
        let default_cell = Cell::empty(template.available_tiles());
        let grid = Grid::with_fill(layout, default_cell);
        let collapsed: Vec<(HexCoord, TileId, Vec<TileId>)> =
            Vec::with_capacity(grid.layout.size());
        Self {
            template,
            grid,
            collapsed,
            pending: HashMap::new(),
            next: Some(layout.center()),
            masked: None,
            induced: Vec::new(),
            pending_induced: Vec::new(),
            depth: HashMap::new(),
            rejected: Some(Vec::new()),
            stats: Statistics::default(),
            backtrack_run: 0,
            budget: DEFAULT_BUDGET_FACTOR * layout.size(),
            last_restored: None,
            last_collapsed: None,
            recorder: None,
            rand: seed.into(),
        }
    }

    /// Log every collapse as it happens.
    pub fn with_event_recorder(mut self, with_pending: bool) -> Self {
        self.recorder = Some(Recorder {
            with_pending,
            events: Vec::new(),
        });
        self
    }

    /// Set the collapse budget; `step` fails once this many collapses were made.
    pub fn with_budget(mut self, budget: usize) -> Self {
        self.budget = budget;
        self
    }

    /// Set the collapse budget to `factor` collapses per cell of the layout, the rule the default
    /// budget uses with `DEFAULT_BUDGET_FACTOR`.
    pub fn with_budget_factor(self, factor: usize) -> Self {
        let budget = factor * self.grid.layout.size();
        self.with_budget(budget)
    }

    pub fn budget(&self) -> usize {
        self.budget
    }

    /// The one uncollapsed cell allowed to hold a rejected-tile mask in its domain, if any.
    pub fn masked(&self) -> Option<HexCoord> {
        self.masked
    }

    pub fn stats(&self) -> &Statistics {
        &self.stats
    }

    pub fn events(&self) -> &[CollapseEvent] {
        self.recorder.as_ref().map_or(&[], |r| &r.events)
    }

    pub fn rand(self) -> impl Rng {
        self.rand
    }

    pub fn alternatives(&self, coord: HexCoord) -> FixedBitSet {
        let mut alts = FixedBitSet::with_capacity(self.template.available_tiles());
        alts.set_range(.., true);
        for neighbour in coord.neighbours() {
            let Some(Cell::Collapsed(tile)) = self.grid.get(neighbour) else {
                continue;
            };
            for (offset, compatible) in self.template.compatible_tiles(*tile) {
                if neighbour + offset == coord {
                    alts.intersect_with(compatible);
                }
            }
        }
        alts
    }

    pub fn propagate(&mut self, coord: HexCoord, tile: TileId) {
        for (offset, compatible) in self.template.compatible_tiles(tile) {
            let neighbour = coord + offset;
            if let Some(neighbour_cell) = self.grid.get_mut(neighbour) {
                neighbour_cell.retain(compatible);
                if let Cell::Alternatives(num_alts, _) = neighbour_cell {
                    self.pending.insert(neighbour, *num_alts);
                }
            }
        }
    }

    pub fn rewind(&mut self) -> Result<(), WFCError> {
        let (last_coord, last_tile, mut last_rejected) =
            self.collapsed.pop().ok_or(WFCError::HistoryExhausted)?;
        self.induced.pop();
        self.depth.remove(&last_coord);
        self.stats.rewinds += 1;
        self.backtrack_run += 1;
        self.stats.max_backtrack_depth = self.stats.max_backtrack_depth.max(self.backtrack_run);
        self.last_restored = Some(last_coord);
        // The rejected list of the previously masked cell is about to be replaced by the popped
        // entry's, so its mask is dropped by recomputing its domain from collapsed neighbours.
        if let Some(masked) = self.masked.take() {
            if let Some(Cell::Alternatives(_, _)) = self.grid.get(masked) {
                let alternatives = self.alternatives(masked);
                self.pending.insert(masked, alternatives.count_ones(..));
                self.grid[masked].set_alternatives(alternatives);
            }
        }
        assert!(!last_rejected.contains(&last_tile));
        last_rejected.push(last_tile);
        let mut alternatives = self.alternatives(last_coord);
        for tile in &last_rejected {
            alternatives.set(*tile, false);
        }
        self.pending.insert(last_coord, alternatives.count_ones(..));
        self.grid[last_coord] = Cell::empty(self.template.available_tiles());
        self.grid[last_coord].set_alternatives(alternatives);
        for neighbour in last_coord.neighbours() {
            if let Some(Cell::Alternatives(_, _)) = self.grid.get(neighbour) {
                let alternatives = self.alternatives(neighbour);
                self.pending.insert(neighbour, alternatives.count_ones(..));
                self.grid[neighbour].set_alternatives(alternatives);
            }
        }
        // Because self.rejected refers to the cell at `last_coord` it is important this is the
        // next cell that gets collapsed.
        self.rejected = Some(last_rejected);
        self.next = Some(last_coord);
        self.masked = Some(last_coord);
        Ok(())
    }

    /// Step until the map is complete or generation fails.
    pub fn run(&mut self) -> Result<(), WFCError> {
        self.run_with(|_| {})
    }

    /// Like `run`, calling `on_step` after every step that did work.
    pub fn run_with(&mut self, mut on_step: impl FnMut(&Self)) -> Result<(), WFCError> {
        while self.step()?.is_some() {
            on_step(self);
        }
        Ok(())
    }

    pub fn step(&mut self) -> Result<Option<()>, WFCError> {
        let Some(coord) = self.next else {
            return Ok(None);
        };
        if self.stats.collapses >= self.budget {
            return Err(WFCError::BudgetExceeded(self.budget));
        }
        if let Some(tile) = self.grid[coord].select(&mut self.rand) {
            self.stats.steps += 1;
            self.stats.collapses += 1;
            self.backtrack_run = 0;
            self.masked = None;
            self.grid[coord].collapse(tile);
            let rejected = self.rejected.replace(Vec::new()).unwrap();
            assert!(tile < self.template.available_tiles());
            assert!(!rejected.contains(&tile));
            self.depth.insert(coord, self.collapsed.len());
            self.collapsed.push((coord, tile, rejected));
            self.induced.push(std::mem::take(&mut self.pending_induced));
            self.propagate(coord, tile);
            self.pending.remove(&coord);
            self.last_collapsed = Some(coord);
            if self.recorder.is_some() {
                self.record_collapse(coord, tile);
            }
            self.next = self
                .pending
                .iter()
                .max_by_key(|(coord, score)| (Reverse(*score), coord.q, coord.r))
                .map(|(coord, _)| *coord);
        } else {
            let expected = self.last_restored == Some(coord)
                || self
                    .last_collapsed
                    .is_some_and(|last| last.neighbours().any(|n| n == coord));
            // Only a step that jumped back did work; a failed jump leaves the statistics alone.
            self.backjump(coord)?;
            self.stats.steps += 1;
            if !expected {
                self.stats.stale_failures += 1;
            }
        }
        Ok(Some(()))
    }

    /// Graph-based backjumping (D7): `dead` has no alternative left. Its domain depends only on
    /// its collapsed neighbours and its rejected tiles on the induced parents carried with it,
    /// so jump to the newest of those, undoing everything above it, and blame the rest on it.
    fn backjump(&mut self, dead: HexCoord) -> Result<(), WFCError> {
        let mut conflict: Vec<HexCoord> = dead
            .neighbours()
            .filter(|neighbour| self.depth.contains_key(neighbour))
            .collect();
        for cell in self.pending_induced.drain(..) {
            if !conflict.contains(&cell) {
                conflict.push(cell);
            }
        }
        let Some(target) = conflict.iter().copied().max_by_key(|cell| self.depth[cell]) else {
            return Err(WFCError::HistoryExhausted);
        };
        let skip = self.collapsed.len() - 1 - self.depth[&target];
        if skip > 0 {
            self.stats.jumps += 1;
            self.stats.skipped += skip;
            self.stats.max_skip = self.stats.max_skip.max(skip);
        }
        for _ in 0..skip {
            self.undo_top();
        }
        let mut induced = self.induced.last().cloned().unwrap_or_default();
        for cell in conflict {
            if cell != target && !induced.contains(&cell) {
                induced.push(cell);
            }
        }
        self.rewind()?;
        self.pending_induced = induced;
        Ok(())
    }

    /// Undo the newest collapse without rejecting its tile: it is not part of the conflict.
    fn undo_top(&mut self) {
        let (coord, _, _) = self.collapsed.pop().unwrap();
        self.induced.pop();
        self.depth.remove(&coord);
        self.stats.rewinds += 1;
        self.backtrack_run += 1;
        self.stats.max_backtrack_depth = self.stats.max_backtrack_depth.max(self.backtrack_run);
        let alternatives = self.alternatives(coord);
        self.pending.insert(coord, alternatives.count_ones(..));
        self.grid[coord] = Cell::empty(self.template.available_tiles());
        self.grid[coord].set_alternatives(alternatives);
        for neighbour in coord.neighbours() {
            if let Some(Cell::Alternatives(_, _)) = self.grid.get(neighbour) {
                let alternatives = self.alternatives(neighbour);
                self.pending.insert(neighbour, alternatives.count_ones(..));
                self.grid[neighbour].set_alternatives(alternatives);
            }
        }
    }

    fn record_collapse(&mut self, coord: HexCoord, tile: TileId) {
        let Some(recorder) = self.recorder.as_mut() else {
            return;
        };
        let completed = coord
            .neighbours()
            .all(|n| !matches!(self.grid.get(n), Some(Cell::Alternatives(0, _))));
        let pending = (completed && recorder.with_pending)
            .then(|| self.pending.iter().map(|(c, n)| (*c, *n)).collect());
        recorder.events.push(CollapseEvent {
            coord,
            tile,
            completed,
            pending,
        });
    }

    pub fn export(&self) -> Result<Grid<Layout, Item>, WFCError> {
        let data: Vec<_> = self
            .grid
            .iter_data()
            .map(|cell| match cell {
                Cell::Collapsed(tile) => Ok(self.template.contribution(*tile)),
                Cell::Alternatives(_, _) => Err(WFCError::CellNotCollapsed),
            })
            .collect::<Result<_, _>>()?;

        Ok(Grid::with_data(self.grid.layout, data))
    }
}

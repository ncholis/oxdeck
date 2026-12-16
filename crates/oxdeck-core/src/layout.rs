//! Pane tree for one workspace. Sizes are logical pixels chosen by the caller.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Space between neighbouring panes, also the divider's grab area.
pub const GAP: f32 = 6.;

/// Direction in which the two halves of a split follow each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Axis {
    /// Side by side.
    Horizontal,
    /// One above the other.
    Vertical,
}

/// Where a pane goes relative to an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// Before it, horizontally.
    Left,
    /// After it, horizontally.
    Right,
    /// Before it, vertically.
    Above,
    /// After it, vertically.
    Below,
}

/// A pane holding any number of application tabs. Empty panes wait for an app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Leaf {
    /// Persistent identity.
    pub id: Uuid,
    /// Profile IDs in tab order.
    pub tabs: Vec<Uuid>,
    /// Selected tab.
    pub active: Option<Uuid>,
}

impl Leaf {
    /// Create a pane, with an app or empty.
    pub fn new(app: Option<Uuid>) -> Self {
        Self {
            id: Uuid::new_v4(),
            tabs: app.into_iter().collect(),
            active: app,
        }
    }

    /// Selected tab, falling back to the first one.
    pub fn shown(&self) -> Option<Uuid> {
        self.active
            .filter(|id| self.tabs.contains(id))
            .or(self.tabs.first().copied())
    }
}

/// Node of a workspace's pane tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Pane {
    /// Visible pane.
    Leaf(Leaf),
    /// Two subtrees with a movable divider.
    Split {
        /// Persistent identity.
        id: Uuid,
        /// Layout direction.
        axis: Axis,
        /// First half's share in thousandths.
        share: u16,
        /// Left or upper half.
        first: Box<Pane>,
        /// Right or lower half.
        second: Box<Pane>,
    },
}

/// Axis-aligned rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    /// Left and top.
    pub pos: [f32; 2],
    /// Width and height.
    pub size: [f32; 2],
}

/// One pane after fitting the tree into an area.
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    /// Pane content, including tabs folded in from neighbours.
    pub leaf: Leaf,
    /// Position including the pane header.
    pub area: Area,
}

/// A movable boundary between two halves.
#[derive(Debug, Clone, PartialEq)]
pub struct Divider {
    /// Split to pass to [`Pane::set_share`].
    pub split: Uuid,
    /// Layout direction of the split.
    pub axis: Axis,
    /// Grab area.
    pub area: Area,
    /// Start of the first half along the axis.
    pub origin: f32,
    /// Length shared by both halves.
    pub extent: f32,
    /// Smallest and largest first half.
    pub limits: [f32; 2],
}

/// Minimum pane size for the given tab, or for an empty pane.
pub type MinSize<'a> = &'a dyn Fn(Option<Uuid>) -> [f32; 2];

impl Pane {
    /// All panes in visual order.
    pub fn leaves(&self) -> Vec<&Leaf> {
        match self {
            Self::Leaf(leaf) => vec![leaf],
            Self::Split { first, second, .. } => {
                let mut all = first.leaves();
                all.extend(second.leaves());
                all
            }
        }
    }

    /// Edit a pane by ID.
    pub fn leaf_mut(&mut self, id: Uuid) -> Option<&mut Leaf> {
        match self {
            Self::Leaf(leaf) => (leaf.id == id).then_some(leaf),
            Self::Split { first, second, .. } => first.leaf_mut(id).or_else(|| second.leaf_mut(id)),
        }
    }

    /// Add an application to a pane, or select it there.
    pub fn add_tab(&mut self, leaf: Uuid, app: Uuid) {
        if let Some(leaf) = self.leaf_mut(leaf) {
            if !leaf.tabs.contains(&app) {
                leaf.tabs.push(app);
            }
            leaf.active = Some(app);
        }
    }

    /// Pane containing an application.
    pub fn leaf_of(&self, app: Uuid) -> Option<Uuid> {
        self.leaves()
            .into_iter()
            .find(|leaf| leaf.tabs.contains(&app))
            .map(|leaf| leaf.id)
    }

    /// Split a pane, giving half of it to `new`. False if the target is missing.
    pub fn split(&mut self, target: Uuid, side: Side, new: Leaf) -> bool {
        match self {
            Self::Leaf(leaf) if leaf.id == target => {
                let old = Box::new(Self::Leaf(leaf.clone()));
                let new = Box::new(Self::Leaf(new));
                let (first, second) = match side {
                    Side::Left | Side::Above => (new, old),
                    Side::Right | Side::Below => (old, new),
                };
                *self = Self::Split {
                    id: Uuid::new_v4(),
                    axis: match side {
                        Side::Left | Side::Right => Axis::Horizontal,
                        Side::Above | Side::Below => Axis::Vertical,
                    },
                    share: 500,
                    first,
                    second,
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                // Only one subtree can own the ID.
                if first.leaf_mut(target).is_some() {
                    first.split(target, side, new)
                } else {
                    second.split(target, side, new)
                }
            }
        }
    }

    /// Drop a pane. Its sibling takes over the space. None if nothing is left.
    pub fn without_leaf(self, id: Uuid) -> Option<Self> {
        self.filter(&mut |leaf| leaf.id != id)
    }

    /// Drop applications that fail the test, with any pane this empties.
    pub fn retain_apps(self, keep: &dyn Fn(Uuid) -> bool) -> Option<Self> {
        self.filter(&mut |leaf| {
            let before = leaf.tabs.len();
            leaf.tabs.retain(|id| keep(*id));
            leaf.active = leaf.shown();
            before == 0 || !leaf.tabs.is_empty()
        })
    }

    fn filter(self, keep: &mut dyn FnMut(&mut Leaf) -> bool) -> Option<Self> {
        match self {
            Self::Leaf(mut leaf) => keep(&mut leaf).then_some(Self::Leaf(leaf)),
            Self::Split {
                id,
                axis,
                share,
                first,
                second,
            } => match (first.filter(keep), second.filter(keep)) {
                (Some(first), Some(second)) => Some(Self::Split {
                    id,
                    axis,
                    share,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (one, other) => one.or(other),
            },
        }
    }

    /// Move a divider.
    pub fn set_share(&mut self, split: Uuid, value: u16) {
        if let Self::Split {
            id,
            share,
            first,
            second,
            ..
        } = self
        {
            if *id == split {
                *share = value.min(1000);
            } else {
                first.set_share(split, value);
                second.set_share(split, value);
            }
        }
    }

    fn min_size(&self, min: MinSize) -> [f32; 2] {
        match self {
            Self::Leaf(leaf) => min(leaf.shown()),
            Self::Split {
                axis,
                first,
                second,
                ..
            } => {
                let (a, b) = (first.min_size(min), second.min_size(min));
                match axis {
                    Axis::Horizontal => [a[0] + GAP + b[0], a[1].max(b[1])],
                    Axis::Vertical => [a[0].max(b[0]), a[1] + GAP + b[1]],
                }
            }
        }
    }

    /// Whether every pane can have its minimum size at once.
    pub fn fits(&self, size: [f32; 2], min: MinSize) -> bool {
        let need = self.min_size(min);
        need[0] <= size[0] + 0.5 && need[1] <= size[1] + 0.5
    }

    /// Position the panes. While they do not fit, the least recently used one becomes
    /// tabs of its neighbour. `recent` lists pane IDs, most recent last.
    pub fn arrange(&self, area: Area, min: MinSize, recent: &[Uuid]) -> (Vec<Slot>, Vec<Divider>) {
        let mut tree = self.clone();
        while !tree.fits(area.size, min) {
            let mut leaves: Vec<_> = tree.leaves().iter().map(|leaf| leaf.id).collect();
            leaves.sort_by_key(|leaf| recent.iter().position(|id| id == leaf));
            // The most recent pane stays, whatever happens to the others.
            leaves.pop();
            let need = tree.min_size(min);
            let mut folded = leaves.iter().map(|leaf| tree.clone().fold(*leaf));
            let helps = folded.clone().find(|next| {
                let after = next.min_size(min);
                (0..2).any(|i| need[i] > area.size[i] + 0.5 && after[i] < need[i])
            });
            let Some(next) = helps.or_else(|| folded.next()) else {
                break;
            };
            tree = next;
        }
        let (mut slots, mut dividers) = (Vec::new(), Vec::new());
        tree.place(area, min, &mut slots, &mut dividers);
        (slots, dividers)
    }

    fn fold(self, victim: Uuid) -> Self {
        let Self::Split {
            id,
            axis,
            share,
            first,
            second,
        } = self
        else {
            return self;
        };
        match (*first, *second) {
            (Self::Leaf(gone), mut rest) | (mut rest, Self::Leaf(gone)) if gone.id == victim => {
                rest.first_leaf().tabs.extend(gone.tabs);
                rest
            }
            (first, second) => Self::Split {
                id,
                axis,
                share,
                first: Box::new(first.fold(victim)),
                second: Box::new(second.fold(victim)),
            },
        }
    }

    fn first_leaf(&mut self) -> &mut Leaf {
        match self {
            Self::Leaf(leaf) => leaf,
            Self::Split { first, .. } => first.first_leaf(),
        }
    }

    fn place(&self, area: Area, min: MinSize, slots: &mut Vec<Slot>, dividers: &mut Vec<Divider>) {
        let Self::Split {
            id,
            axis,
            share,
            first,
            second,
        } = self
        else {
            if let Self::Leaf(leaf) = self {
                slots.push(Slot {
                    leaf: leaf.clone(),
                    area,
                });
            }
            return;
        };
        let i = match axis {
            Axis::Horizontal => 0,
            Axis::Vertical => 1,
        };
        let extent = (area.size[i] - GAP).max(0.);
        let low = first.min_size(min)[i].min(extent);
        let high = (extent - second.min_size(min)[i]).max(low);
        let length = (extent * f32::from(*share) / 1000.).clamp(low, high);
        let (mut a, mut bar, mut b) = (area, area, area);
        a.size[i] = length;
        bar.pos[i] += length;
        bar.size[i] = GAP;
        b.pos[i] += length + GAP;
        b.size[i] = extent - length;
        first.place(a, min, slots, dividers);
        dividers.push(Divider {
            split: *id,
            axis: *axis,
            area: bar,
            origin: area.pos[i],
            extent,
            limits: [low, high],
        });
        second.place(b, min, slots, dividers);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: MinSize = &|_| [300., 200.];

    fn area(w: f32, h: f32) -> Area {
        Area {
            pos: [10., 20.],
            size: [w, h],
        }
    }

    /// Left pane `a`, right column `b` over `c`.
    fn three() -> (Pane, [Uuid; 3], [Uuid; 3]) {
        let apps = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        let leaves = apps.map(|app| Leaf::new(Some(app)));
        let ids = [leaves[0].id, leaves[1].id, leaves[2].id];
        let [a, b, c] = leaves;
        let mut tree = Pane::Leaf(a);
        assert!(tree.split(ids[0], Side::Right, b));
        assert!(tree.split(ids[1], Side::Below, c));
        (tree, apps, ids)
    }

    #[test]
    fn folds_oldest_and_returns_when_there_is_room() {
        let (tree, apps, ids) = three();
        let (slots, dividers) = tree.arrange(area(1006., 606.), MIN, &ids);
        assert_eq!((slots.len(), dividers.len()), (3, 2));
        assert_eq!(slots[0].area.size, [500., 606.]);
        assert_eq!(slots[2].area.pos, [516., 326.]);
        // Too short for the column: b is older than c, so b becomes a tab of c.
        let recent = [ids[1], ids[2], ids[0]];
        let (slots, _) = tree.arrange(area(1006., 300.), MIN, &recent);
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[1].leaf.shown(), Some(apps[2]));
        assert_eq!(slots[1].leaf.tabs, [apps[2], apps[1]]);
        // Folding the old left pane would not make the column shorter.
        let (slots, _) = tree.arrange(area(1006., 300.), MIN, &ids);
        assert_eq!(slots[0].leaf.tabs, [apps[0]]);
        // Room for one pane only: the most recent survives and takes everything.
        let (slots, dividers) = tree.arrange(area(200., 100.), MIN, &recent);
        assert_eq!((slots.len(), dividers.len()), (1, 0));
        assert_eq!(slots[0].leaf.shown(), Some(apps[0]));
        assert_eq!(slots[0].leaf.tabs.len(), 3);
        assert_eq!(slots[0].area, area(200., 100.));
        assert_eq!(tree.arrange(area(1006., 606.), MIN, &recent).0.len(), 3);
    }

    #[test]
    fn dividers_stop_at_minimum_sizes() {
        let (mut tree, _, ids) = three();
        let split = tree.arrange(area(1006., 606.), MIN, &ids).1;
        let outer = split
            .iter()
            .find(|d| d.axis == Axis::Horizontal)
            .map(|d| (d.split, d.limits));
        assert_eq!(outer.map(|o| o.1), Some([300., 700.]));
        for (share, width) in [(10, 300.), (990, 700.), (400, 400.)] {
            tree.set_share(outer.map(|o| o.0).unwrap_or_default(), share);
            let (slots, _) = tree.arrange(area(1006., 606.), MIN, &ids);
            assert_eq!(slots[0].area.size[0], width);
        }
    }

    #[test]
    fn removing_apps_collapses_their_panes() {
        let (tree, apps, ids) = three();
        assert_eq!(tree.leaf_of(apps[1]), Some(ids[1]));
        let tree = tree.retain_apps(&|id| id != apps[1]);
        let ids_left: Vec<_> = tree.iter().flat_map(|t| t.leaves()).map(|l| l.id).collect();
        assert_eq!(ids_left, [ids[0], ids[2]]);
        let tree = tree.and_then(|t| t.without_leaf(ids[0]));
        assert!(matches!(&tree, Some(Pane::Leaf(leaf)) if leaf.id == ids[2]));
        assert!(tree.and_then(|t| t.retain_apps(&|_| false)).is_none());
    }
}

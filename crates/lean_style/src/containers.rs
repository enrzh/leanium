//! Query containers: how large the elements are that `@container` rules and
//! `cqw` units refer to. Layout knows, so styling and layout take turns; see
//! [`StyleMap::resize_containers`](crate::StyleMap::resize_containers).
//!
//! A style has the number of the innermost container around it as an inherited
//! value. That way everything that shares or compares styles takes containers
//! into account by itself. Containers that are alike have the same number.

use std::collections::HashMap;
use std::mem::size_of;

use lean_dom::NodeId;

use crate::properties::ComputedStyle;
use crate::rules::FastMap;
use crate::values::{ContainerNames, ContainerType};

/// The size of the content box of an element with a `container-type`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContainerSize {
    /// The element.
    pub node: NodeId,
    /// In CSS px.
    pub width: f32,
    /// In CSS px. Only counts with `container-type: size`.
    pub height: f32,
}

/// A container as the elements in it see it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Scope {
    /// The number of the next one around it.
    outer: u16,
    names: ContainerNames,
    pub width: f32,
    /// If it can be asked for.
    pub height: Option<f32>,
    /// Its font size.
    pub em: f32,
    /// What `cqw` and `cqh` are a hundredth of.
    units: (Option<f32>, Option<f32>),
}

/// A scope without its names, for finding equal ones.
type Key = (u16, u32, Option<u32>, u32);

#[derive(Default)]
pub(crate) struct Containers {
    /// By node index, as layout reported them.
    sizes: FastMap<u32, (f32, f32)>,
    /// Number 0 stands for none, so these start with 1.
    scopes: Vec<Scope>,
    known: HashMap<Key, Vec<u16>>,
}

impl Containers {
    pub fn is_empty(&self) -> bool {
        self.sizes.is_empty()
    }

    /// Whether many scopes are left over from earlier sizes.
    pub fn is_crowded(&self) -> bool {
        self.scopes.len() > (1000 + 4 * self.sizes.len()).min(50_000)
    }

    /// The same sizes with nothing derived from them.
    pub fn renewed(self) -> Self {
        Containers {
            sizes: self.sizes,
            ..Default::default()
        }
    }

    pub fn size(&self, node: NodeId) -> Option<(f32, f32)> {
        self.sizes.get(&(node.index() as u32)).copied()
    }

    pub fn forget(&mut self, node: NodeId) {
        self.sizes.remove(&(node.index() as u32));
    }

    /// Takes the sizes of all containers. Returns those that are different.
    pub fn resize(&mut self, sizes: &[ContainerSize]) -> Vec<NodeId> {
        let of = |s: &ContainerSize| (s.node.index() as u32, (s.width, s.height));
        let new: FastMap<u32, (f32, f32)> = sizes.iter().map(of).collect();
        let changed = |s: &&ContainerSize| self.size(s.node) != Some((s.width, s.height));
        let mut out: Vec<NodeId> = sizes.iter().filter(changed).map(|s| s.node).collect();
        let gone = self.sizes.keys().filter(|k| !new.contains_key(k));
        out.extend(gone.filter_map(|k| NodeId::from_index(*k as usize)));
        self.sizes = new;
        out
    }

    fn scope(&self, number: u16) -> Option<&Scope> {
        self.scopes.get((number as usize).checked_sub(1)?)
    }

    /// The number for the content of an element with this style and size.
    pub fn enter(&mut self, style: &ComputedStyle, (width, height): (f32, f32)) -> u16 {
        let outer = style.text.container;
        let height = match style.rare.container_type {
            ContainerType::Normal => return outer,
            ContainerType::InlineSize => None,
            ContainerType::Size => Some(height),
        };
        let around = self.scope(outer).map_or((None, None), |s| s.units);
        let scope = Scope {
            outer,
            names: style.rare.container_name.clone(),
            width,
            height,
            em: style.text.font_size,
            units: (Some(width), height.or(around.1)),
        };
        let key = (
            outer,
            width.to_bits(),
            height.map(f32::to_bits),
            scope.em.to_bits(),
        );
        let same = self.known.entry(key).or_default();
        if let Some(n) = same.iter().find(|n| self.scopes[**n as usize - 1] == scope) {
            return *n;
        }
        // That many different sizes do not occur.
        let Ok(number) = u16::try_from(self.scopes.len() + 1) else {
            return outer;
        };
        self.scopes.push(scope);
        same.push(number);
        number
    }

    /// The nearest container that has the name and can answer.
    pub fn find(&self, mut number: u16, name: Option<&str>, with_height: bool) -> Option<&Scope> {
        loop {
            let s = self.scope(number)?;
            let named = name.is_none_or(|n| s.names.has(n));
            if named && (s.height.is_some() || !with_height) {
                return Some(s);
            }
            number = s.outer;
        }
    }

    /// What `cqw` and `cqh` are a hundredth of.
    pub fn units(&self, number: u16, viewport: (f32, f32)) -> (f32, f32) {
        let own = self.scope(number).map_or((None, None), |s| s.units);
        (own.0.unwrap_or(viewport.0), own.1.unwrap_or(viewport.1))
    }

    pub fn bytes(&self) -> usize {
        let known = size_of::<(Key, Vec<u16>)>() + 4;
        self.sizes.capacity() * 13
            + self.scopes.capacity() * size_of::<Scope>()
            + self.known.capacity() * known
    }
}

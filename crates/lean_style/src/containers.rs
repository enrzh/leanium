//! Query containers: how large the elements are that `@container` rules and
//! `cqw` units refer to. Layout knows, so styling and layout take turns; see
//! [`StyleMap::resize_containers`](crate::StyleMap::resize_containers).
//!
//! A style has the number of the innermost container around it as an inherited
//! value. That way everything that shares or compares styles takes containers
//! into account by itself.
//!
//! What counts is not how large a container is but how it answers the
//! questions of the elements in it: the `@container` rules that would apply to
//! them otherwise, and how much `cqw` is. Those that answer alike have the
//! same number, and one that is not asked anything has the number of what is
//! around it, so that its size makes no difference to the styles.

use std::mem::size_of;
use std::rc::Rc;

use lean_dom::{Document, NodeId};

use crate::map::PSEUDOS;
use crate::media::StyleQuery;
use crate::properties::ComputedStyle;
use crate::rules::{FastMap, PageMap};
use crate::values::ContainerType;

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

/// Something that elements ask containers: a position in [`Questions`] from 1
/// on, or [`UNITS`].
pub(crate) type Question = u16;
/// How much `cqw` and `cqh` are.
pub(crate) const UNITS: Question = 0;

/// The `@container` rules about sizes of all sheets. An answer to one of them
/// is some bytes at a fixed place; see [`StyleQuery::ask`].
#[derive(Default)]
pub(crate) struct Questions {
    /// With the position of the answer.
    all: Vec<(Rc<StyleQuery>, usize)>,
    /// The numbers by address.
    numbers: FastMap<usize, Question>,
    /// The answers where there is no container.
    none: Vec<u8>,
}

impl Questions {
    pub fn add(&mut self, query: &Rc<StyleQuery>) {
        let key = Rc::as_ptr(query) as usize;
        // That many do not occur; those beyond are never true.
        let number = Question::try_from(self.all.len() + 1);
        if let (Ok(number), false) = (number, self.numbers.contains_key(&key)) {
            if query.asks_size() {
                self.numbers.insert(key, number);
                self.all.push((query.clone(), self.none.len()));
                query.ask(None, 0.0, &mut self.none);
            }
        }
        for other in query.next.iter().chain(&query.outer) {
            self.add(other);
        }
    }

    /// The numbers of a query and those it is in.
    pub fn list(&self, query: &StyleQuery, out: &mut Vec<Question>) {
        let key = std::ptr::from_ref(query) as usize;
        out.extend(self.numbers.get(&key));
        for other in query.next.iter().chain(&query.outer) {
            self.list(other, out);
        }
    }

    fn get(&self, number: Question) -> Option<&(Rc<StyleQuery>, usize)> {
        self.all.get((number as usize).checked_sub(1)?)
    }

    /// How many there are.
    pub fn count(&self) -> usize {
        self.all.len()
    }

    pub fn bytes(&self) -> usize {
        self.all.capacity() * 16 + self.numbers.capacity() * 17 + self.none.capacity()
    }
}

/// A container as the elements in it see it.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Scope {
    answers: Box<[u8]>,
    /// What `cqw` and `cqh` are a hundredth of, as bits.
    units: (Option<u32>, Option<u32>),
}

#[derive(Default)]
pub(crate) struct Containers {
    /// By node index, as layout reported them.
    sizes: FastMap<u32, (f32, f32)>,
    /// Number 0 stands for none, so these start with 1.
    scopes: Vec<Scope>,
    known: PageMap<Scope, u16>,
    /// Different sets of questions; the first one is empty.
    sets: Vec<Rc<[Question]>>,
    /// By node index: the sets of an element and its pseudo-elements. Some
    /// may not ask any more.
    users: FastMap<u32, [u32; 2]>,
    /// Users that nobody has looked at yet.
    new_users: Vec<u32>,
    /// A container may be of another kind now, so look at all users.
    moved: bool,
    /// What each container is asked.
    asked: FastMap<u32, Vec<Question>>,
}

impl Containers {
    pub fn is_empty(&self) -> bool {
        self.sizes.is_empty()
    }

    /// Elements may be in other containers now.
    pub fn moved(&mut self) {
        self.moved = true;
    }

    /// Whether many scopes are left over from earlier sizes.
    pub fn is_crowded(&self) -> bool {
        self.scopes.len() > (1000 + 4 * self.sizes.len()).min(50_000)
    }

    /// The same sizes, for styling everything again. With the same sheets the
    /// questions are the same.
    pub fn renewed(self, same_sheets: bool) -> Self {
        let asked = if same_sheets {
            self.asked
        } else {
            FastMap::default()
        };
        Containers {
            sizes: self.sizes,
            asked,
            ..Default::default()
        }
    }

    pub fn size(&self, node: NodeId) -> Option<(f32, f32)> {
        self.sizes.get(&(node.index() as u32)).copied()
    }

    /// Whether an element asks about this one.
    pub fn is_asked(&self, node: NodeId) -> bool {
        self.asked.contains_key(&(node.index() as u32))
    }

    /// Whether it makes no difference to an element whether the container with
    /// the number `a` or `b` is around it.
    pub fn is_same_for(&self, questions: &Questions, node: NodeId, a: u16, b: u16) -> bool {
        let i = node.index() as u32;
        if self.sizes.contains_key(&i) {
            return false;
        }
        let Some(sets) = self.users.get(&i).filter(|_| a != b) else {
            return true;
        };
        let (a, b) = (self.scope(a), self.scope(b));
        let mut all = sets.iter().flat_map(|s| self.sets[*s as usize].iter());
        all.all(|&q| {
            if q == UNITS {
                return a.map_or((None, None), |a| a.units) == b.map_or((None, None), |b| b.units);
            }
            let Some((query, place)) = questions.get(q) else {
                return false;
            };
            let of = |s: Option<&'_ Scope>, i: usize| match s {
                Some(s) => s.answers.get(i).copied(),
                None => questions.none.get(i).copied(),
            };
            (*place..place + query.answer_len()).all(|i| of(a, i) == of(b, i))
        })
    }

    pub fn forget(&mut self, node: NodeId) {
        let i = node.index() as u32;
        self.sizes.remove(&i);
        self.users.remove(&i);
        self.asked.remove(&i);
    }

    /// The number of a set of questions.
    pub fn set(&mut self, mut questions: Vec<Question>) -> u32 {
        if questions.is_empty() {
            return 0;
        }
        questions.sort_unstable();
        questions.dedup();
        if self.sets.is_empty() {
            self.sets.push(Rc::from([]));
        }
        let known = self.sets.iter().position(|s| **s == *questions);
        let set = known.unwrap_or_else(|| {
            self.sets.push(questions.into());
            self.sets.len() - 1
        });
        set as u32
    }

    /// Notes the sets of what an element and its pseudo-elements asked.
    #[inline]
    pub fn user(&mut self, node: NodeId, element: u32, pseudo: [u32; PSEUDOS]) {
        if element != 0 || pseudo != [0; PSEUDOS] {
            self.add_user(node, element, pseudo);
        }
    }

    fn add_user(&mut self, node: NodeId, element: u32, pseudo: [u32; PSEUDOS]) {
        let mut some = pseudo.into_iter().filter(|s| *s != 0);
        let first = some.next().unwrap_or(0);
        let inside = match some.any(|s| s != first) {
            false => first,
            true => {
                let all = pseudo.into_iter().filter(|s| *s != 0);
                let all = all.flat_map(|s| self.sets[s as usize].to_vec()).collect();
                self.set(all)
            }
        };
        let (i, sets) = (node.index() as u32, [element, inside]);
        if self.users.insert(i, sets) != Some(sets) {
            self.new_users.push(i);
        }
    }

    /// Finds out what new users ask which containers. Returns those that were
    /// not asked that before; what is in them has to be styled again. `style`
    /// gives the style of an element.
    pub fn introduce<'s>(
        &mut self,
        doc: &Document,
        flat: bool,
        questions: &Questions,
        style: impl Fn(NodeId) -> Option<&'s ComputedStyle>,
    ) -> Vec<NodeId> {
        let mut out = Vec::new();
        if self.sizes.is_empty() {
            return out;
        }
        let mut users = std::mem::take(&mut self.new_users);
        if std::mem::take(&mut self.moved) {
            users = self.users.keys().copied().collect();
        }
        let mut open: Vec<Question> = Vec::new();
        for i in users {
            let node = NodeId::from_index(i as usize).filter(|n| doc.is_alive(*n));
            let (Some(node), Some(&[own, inside])) = (node, self.users.get(&i)) else {
                continue;
            };
            let up = |n: NodeId| match flat {
                true => doc.flat_parent(n),
                false => doc.parent(n),
            };
            for (set, start) in [(own, up(node)), (inside, Some(node))] {
                if set == 0 {
                    continue;
                }
                open.clear();
                open.extend_from_slice(&self.sets[set as usize]);
                let mut width = false;
                for n in std::iter::successors(start, |&n| up(n)) {
                    let i = n.index() as u32;
                    let Some(s) = Some(n)
                        .filter(|_| self.sizes.contains_key(&i))
                        .and_then(&style)
                    else {
                        continue;
                    };
                    let has_height = match s.rare.container_type {
                        ContainerType::Normal => continue,
                        ContainerType::InlineSize => false,
                        ContainerType::Size => true,
                    };
                    let asked = self.asked.entry(i).or_default();
                    let before = asked.len();
                    let mut ask = |q: Question| {
                        if !asked.contains(&q) {
                            asked.push(q);
                        }
                    };
                    open.retain(|&q| {
                        if q == UNITS {
                            // The next one has the width; the height may be
                            // further out.
                            if has_height || !width {
                                ask(q);
                            }
                            return !has_height;
                        }
                        let Some((query, _)) = questions.get(q) else {
                            return false;
                        };
                        let here = query.is_for(&s.rare.container_name, has_height);
                        if here {
                            ask(q);
                        }
                        !here
                    });
                    width = true;
                    match asked.len() {
                        0 => drop(self.asked.remove(&i)),
                        len if len > before && !out.contains(&n) => out.push(n),
                        _ => {}
                    }
                    if open.is_empty() {
                        break;
                    }
                }
            }
        }
        out
    }

    /// Takes the sizes of all containers. Returns those that are different.
    pub fn resize(&mut self, sizes: &[ContainerSize]) -> Vec<NodeId> {
        let of = |s: &ContainerSize| (s.node.index() as u32, (s.width, s.height));
        let new: FastMap<u32, (f32, f32)> = sizes.iter().map(of).collect();
        let changed = |s: &&ContainerSize| self.size(s.node) != Some((s.width, s.height));
        let mut out: Vec<NodeId> = sizes.iter().filter(changed).map(|s| s.node).collect();
        let gone = self.sizes.keys().filter(|k| !new.contains_key(k));
        out.extend(gone.filter_map(|k| NodeId::from_index(*k as usize)));
        // There may be containers between those known and their users.
        self.moved |= !out.is_empty();
        self.sizes = new;
        out
    }

    fn scope(&self, number: u16) -> Option<&Scope> {
        self.scopes.get((number as usize).checked_sub(1)?)
    }

    /// The number for the content of an element with this style and size.
    pub fn enter(
        &mut self,
        questions: &Questions,
        node: NodeId,
        style: &ComputedStyle,
        (width, height): (f32, f32),
        rem: f32,
    ) -> u16 {
        self.moved = true;
        let outer = style.text.container;
        let height = match style.rare.container_type {
            ContainerType::Normal => return outer,
            ContainerType::InlineSize => None,
            ContainerType::Size => Some(height),
        };
        let Some(asked) = self.asked.get(&(node.index() as u32)) else {
            return outer;
        };
        let around = self.scope(outer);
        let mut scope = around.cloned().unwrap_or_else(|| Scope {
            answers: questions.none[..].into(),
            units: (None, None),
        });
        let size = QuerySize {
            width,
            height,
            em: style.text.font_size,
        };
        let mut answer = Vec::new();
        for &q in asked {
            if q == UNITS {
                scope.units.0 = Some(width.to_bits());
                if let Some(h) = height {
                    scope.units.1 = Some(h.to_bits());
                }
                continue;
            }
            // Those that cannot be answered here are for the next one.
            let found = questions.get(q);
            let Some((query, place)) =
                found.filter(|q| q.0.is_for(&style.rare.container_name, height.is_some()))
            else {
                continue;
            };
            answer.clear();
            query.ask(Some(&size), rem, &mut answer);
            if let Some(to) = scope.answers.get_mut(*place..place + answer.len()) {
                to.copy_from_slice(&answer);
            }
        }
        match around {
            Some(a) if *a == scope => return outer,
            None if scope.units == (None, None) && *scope.answers == *questions.none => return 0,
            _ => {}
        }
        if let Some(n) = self.known.get(&scope) {
            return *n;
        }
        // That many different ones do not occur.
        let Ok(number) = u16::try_from(self.scopes.len() + 1) else {
            return outer;
        };
        self.scopes.push(scope.clone());
        self.known.insert(scope, number);
        number
    }

    /// How the container with this number answers a query.
    pub fn answer<'a>(
        &'a self,
        questions: &'a Questions,
        number: u16,
        query: &StyleQuery,
    ) -> &'a [u8] {
        let all = self
            .scope(number)
            .map_or(&questions.none[..], |s| &s.answers);
        let key = std::ptr::from_ref(query) as usize;
        let place = questions.numbers.get(&key).and_then(|n| questions.get(*n));
        place.and_then(|p| all.get(p.1..)).unwrap_or(&[])
    }

    /// What `cqw` and `cqh` are a hundredth of.
    pub fn units(&self, number: u16, viewport: (f32, f32)) -> (f32, f32) {
        let (w, h) = self.scope(number).map_or((None, None), |s| s.units);
        let or = |v: Option<u32>, other| v.map_or(other, f32::from_bits);
        (or(w, viewport.0), or(h, viewport.1))
    }

    pub fn bytes(&self) -> usize {
        let answers: usize = self.scopes.iter().map(|s| 2 * s.answers.len()).sum();
        let asked = self.asked.values().map(|a| a.capacity() * 2);
        let sets = self.sets.iter().map(|s| 32 + s.len() * 2);
        self.sizes.capacity() * 13
            + self.scopes.capacity() * size_of::<Scope>()
            + self.known.capacity() * (size_of::<(Scope, u16)>() + 1)
            + answers
            + sets.sum::<usize>()
            + self.users.capacity() * 13
            + self.new_users.capacity() * 4
            + self.asked.capacity() * 33
            + asked.sum::<usize>()
    }
}

/// What a query can ask for.
pub(crate) struct QuerySize {
    pub width: f32,
    /// If it can be asked for.
    pub height: Option<f32>,
    /// The font size of the container.
    pub em: f32,
}

//! OSM entities and a plain graph of them.

use std::collections::{BTreeMap, HashMap};

pub type Id = i64;
pub type Tags = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Node,
    Way,
    Relation,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Node => "node",
            Kind::Way => "way",
            Kind::Relation => "relation",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "node" => Some(Kind::Node),
            "way" => Some(Kind::Way),
            "relation" => Some(Kind::Relation),
            _ => None,
        }
    }
}

/// A reference to one entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct ERef {
    pub kind: Kind,
    pub id: Id,
}

impl ERef {
    pub fn node(id: Id) -> Self {
        Self { kind: Kind::Node, id }
    }
    pub fn way(id: Id) -> Self {
        Self { kind: Kind::Way, id }
    }
    pub fn relation(id: Id) -> Self {
        Self { kind: Kind::Relation, id }
    }
}

impl std::fmt::Display for ERef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.kind.as_str(), self.id)
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Node {
    pub id: Id,
    pub version: u32,
    pub lon: f64,
    pub lat: f64,
    pub tags: Tags,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Way {
    pub id: Id,
    pub version: u32,
    pub nodes: Vec<Id>,
    pub tags: Tags,
}

impl Way {
    pub fn is_closed(&self) -> bool {
        self.nodes.len() > 2 && self.nodes.first() == self.nodes.last()
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Member {
    pub kind: Kind,
    pub id: Id,
    pub role: String,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Relation {
    pub id: Id,
    pub version: u32,
    pub members: Vec<Member>,
    pub tags: Tags,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Entity {
    Node(Node),
    Way(Way),
    Relation(Relation),
}

impl Entity {
    pub fn eref(&self) -> ERef {
        match self {
            Entity::Node(n) => ERef::node(n.id),
            Entity::Way(w) => ERef::way(w.id),
            Entity::Relation(r) => ERef::relation(r.id),
        }
    }

    pub fn tags(&self) -> &Tags {
        match self {
            Entity::Node(n) => &n.tags,
            Entity::Way(w) => &w.tags,
            Entity::Relation(r) => &r.tags,
        }
    }

    pub fn tags_mut(&mut self) -> &mut Tags {
        match self {
            Entity::Node(n) => &mut n.tags,
            Entity::Way(w) => &mut w.tags,
            Entity::Relation(r) => &mut r.tags,
        }
    }

    pub fn version(&self) -> u32 {
        match self {
            Entity::Node(n) => n.version,
            Entity::Way(w) => w.version,
            Entity::Relation(r) => r.version,
        }
    }
}

/// A set of entities, keyed by type and id.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    pub nodes: HashMap<Id, Node>,
    pub ways: HashMap<Id, Way>,
    pub relations: HashMap<Id, Relation>,
}

impl Graph {
    pub fn get(&self, r: ERef) -> Option<Entity> {
        match r.kind {
            Kind::Node => self.nodes.get(&r.id).cloned().map(Entity::Node),
            Kind::Way => self.ways.get(&r.id).cloned().map(Entity::Way),
            Kind::Relation => self.relations.get(&r.id).cloned().map(Entity::Relation),
        }
    }

    pub fn contains(&self, r: ERef) -> bool {
        match r.kind {
            Kind::Node => self.nodes.contains_key(&r.id),
            Kind::Way => self.ways.contains_key(&r.id),
            Kind::Relation => self.relations.contains_key(&r.id),
        }
    }

    pub fn put(&mut self, e: Entity) {
        match e {
            Entity::Node(n) => {
                self.nodes.insert(n.id, n);
            }
            Entity::Way(w) => {
                self.ways.insert(w.id, w);
            }
            Entity::Relation(r) => {
                self.relations.insert(r.id, r);
            }
        }
    }

    pub fn remove(&mut self, r: ERef) -> Option<Entity> {
        match r.kind {
            Kind::Node => self.nodes.remove(&r.id).map(Entity::Node),
            Kind::Way => self.ways.remove(&r.id).map(Entity::Way),
            Kind::Relation => self.relations.remove(&r.id).map(Entity::Relation),
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len() + self.ways.len() + self.relations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Adds every entity of `other` that this graph does not have yet.
    pub fn absorb(&mut self, other: Graph) {
        for (id, n) in other.nodes {
            self.nodes.entry(id).or_insert(n);
        }
        for (id, w) in other.ways {
            self.ways.entry(id).or_insert(w);
        }
        for (id, r) in other.relations {
            self.relations.entry(id).or_insert(r);
        }
    }
}

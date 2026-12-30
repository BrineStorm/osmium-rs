// Ported from util/string_matcher.hpp, tags/matcher.hpp and tags/tags_filter.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Rules to select tags.

use crate::object::Tags;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StringMatcher {
    AlwaysTrue,
    Equal(Vec<u8>),
    Prefix(Vec<u8>),
    Substring(Vec<u8>),
    List(Vec<Vec<u8>>),
}

impl StringMatcher {
    pub fn matches(&self, text: &[u8]) -> bool {
        match self {
            Self::AlwaysTrue => true,
            Self::Equal(other) => text == other,
            Self::Prefix(prefix) => text.starts_with(prefix),
            Self::Substring(part) => {
                part.is_empty() || text.windows(part.len()).any(|window| window == part)
            }
            Self::List(texts) => texts.iter().any(|other| text == other),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagMatcher {
    pub key: StringMatcher,
    /// `None` when only the key counts.
    pub value: Option<StringMatcher>,
    /// Selects the tags with another value.
    pub invert: bool,
}

impl TagMatcher {
    pub fn matches(&self, key: &[u8], value: &[u8]) -> bool {
        let is_value = |matcher: &StringMatcher| matcher.matches(value) != self.invert;
        self.key.matches(key) && self.value.as_ref().is_none_or(is_value)
    }
}

/// The first rule that matches a tag decides whether it is accepted.
#[derive(Clone, Debug, Default)]
pub struct TagsFilter {
    rules: Vec<(bool, TagMatcher)>,
    default: bool,
}

impl TagsFilter {
    pub fn new(default: bool) -> Self {
        Self {
            rules: Vec::new(),
            default,
        }
    }

    pub fn add_rule(&mut self, result: bool, matcher: TagMatcher) {
        self.rules.push((result, matcher));
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn accepts(&self, key: &[u8], value: &[u8]) -> bool {
        let rule = self.rules.iter().find(|rule| rule.1.matches(key, value));
        rule.map_or(self.default, |rule| rule.0)
    }

    pub fn accepts_any(&self, tags: &Tags) -> bool {
        tags.iter().any(|(key, value)| self.accepts(key, value))
    }
}

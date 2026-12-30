// Ported from io/detail/xml_input_format.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Reads XML files.

use crate::bounds::Bounds;
use crate::error::{Error, Result};
use crate::header::Header;
use crate::location::Location;
use crate::object::{
    Changeset, Comment, Data, Entity, Member, NodeRef, Object, TagsBuilder, user_name,
};
use crate::reader::{Output, Parser};
use crate::timestamp::Timestamp;
use crate::types::{self, EntityBits, ItemType};
use crate::xml::{self, Attributes, Handler};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Context {
    Osm,
    OsmChange,
    Bounds,
    Create,
    Modify,
    Delete,
    Node,
    Way,
    Relation,
    Tag,
    Nd,
    Member,
    Changeset,
    Discussion,
    Comment,
    Text,
    ObjectBounds,
    Other,
}

/// The lists in an object. A new one starts every time the elements change
/// between tags and others, and the first of each is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum List {
    None,
    Tags,
    Others,
}

struct State {
    contexts: Vec<Context>,
    header: Header,
    object: Option<Object>,
    changeset: Option<Changeset>,
    list: List,
    has_tags: bool,
    has_others: bool,
    /// Whether the current list is not the first of its kind.
    is_ignored: bool,
    /// The tags of the current object or changeset.
    tags: TagsBuilder,
    /// The tags of the current list when it is ignored.
    ignored_tags: TagsBuilder,
    /// The bytes that ignored lists take in a buffer of the original.
    ignored_size: usize,
    comment_text: Vec<u8>,
}

impl State {
    fn end_ignored_tags(&mut self) {
        self.ignored_size += self.ignored_tags.take().buffer_size();
    }

    fn take_ignored_size(&mut self) -> usize {
        self.end_ignored_tags();
        std::mem::take(&mut self.ignored_size)
    }
}

pub(crate) struct XmlParser {
    parser: xml::Parser,
    state: State,
    types: EntityBits,
}

impl XmlParser {
    pub fn new(types: EntityBits) -> Self {
        Self {
            parser: xml::Parser::new(),
            state: State {
                contexts: Vec::new(),
                header: Header::default(),
                object: None,
                changeset: None,
                list: List::None,
                has_tags: false,
                has_others: false,
                is_ignored: false,
                tags: TagsBuilder::default(),
                ignored_tags: TagsBuilder::default(),
                ignored_size: 0,
                comment_text: Vec::new(),
            },
            types,
        }
    }
}

impl Parser for XmlParser {
    fn feed(&mut self, data: &[u8], last: bool, out: &mut Output) -> Result<()> {
        let mut run = Run {
            state: &mut self.state,
            types: self.types,
            out,
        };
        self.parser.feed(data, last, &mut run)?;
        if last {
            out.set_header(&self.state.header);
        }
        Ok(())
    }
}

fn unknown_element<T>(parent: &str, element: &[u8]) -> Result<T> {
    let start = format!("Unknown element in <{parent}>: ");
    Err(Error::parts(&[start.as_bytes(), element]))
}

fn init_object(object: &mut Object, attributes: &Attributes) -> Result<()> {
    let mut location = Location::default();
    for (name, value) in attributes.iter() {
        match name {
            b"lon" => location.set_lon(value)?,
            b"lat" => location.set_lat(value)?,
            b"user" => object.user = user_name(value).into(),
            _ => object.set_attribute(name, value)?,
        }
    }
    if location.is_set()
        && let Data::Node(own) = &mut object.data
    {
        *own = location;
    }
    Ok(())
}

fn new_changeset(attributes: &Attributes) -> Result<Changeset> {
    let mut changeset = Changeset::default();
    for (name, value) in attributes.iter() {
        let bounds = &mut changeset.bounds;
        match name {
            b"min_lon" => bounds.bottom_left.set_lon(value)?,
            b"min_lat" => bounds.bottom_left.set_lat(value)?,
            b"max_lon" => bounds.top_right.set_lon(value)?,
            b"max_lat" => bounds.top_right.set_lat(value)?,
            b"user" => changeset.user = user_name(value).to_vec(),
            _ => changeset.set_attribute(name, value)?,
        }
    }
    Ok(changeset)
}

fn new_node_ref(attributes: &Attributes) -> Result<NodeRef> {
    let mut node = NodeRef::default();
    for (name, value) in attributes.iter() {
        match name {
            b"ref" => node.id = types::string_to_object_id(value)?,
            b"lon" => node.location.set_lon(value)?,
            b"lat" => node.location.set_lat(value)?,
            _ => {}
        }
    }
    Ok(node)
}

fn new_member(attributes: &Attributes) -> Result<Member> {
    let mut item_type = ItemType::Undefined;
    let mut id = None;
    let mut role: &[u8] = b"";
    for (name, value) in attributes.iter() {
        match name {
            b"type" => item_type = ItemType::from_char(value.first().copied().unwrap_or(0)),
            b"ref" => id = Some(types::string_to_object_id(value)?),
            b"role" => role = value,
            _ => {}
        }
    }
    if !item_type.is_nwr() {
        return Err(Error::new("Unknown type on relation <member>"));
    }
    let id = id.ok_or_else(|| Error::new("Missing ref on relation <member>"))?;
    Member::new(item_type, id, role)
}

fn new_comment(attributes: &Attributes) -> Result<Comment> {
    let mut comment = Comment::default();
    for (name, value) in attributes.iter() {
        match name {
            b"date" => comment.date = Timestamp::parse_start(value)?.0,
            b"uid" => comment.uid = types::string_to_uid(value)?,
            b"user" => comment.user = value.to_vec(),
            _ => {}
        }
    }
    if comment.user.len() > types::MAX_STRING_LENGTH {
        return Err(Error::value("OSM user name is too long"));
    }
    Ok(comment)
}

fn new_bounds(attributes: &Attributes) -> Result<Bounds> {
    let mut min = Location::default();
    let mut max = Location::default();
    for (name, value) in attributes.iter() {
        match name {
            b"minlon" => min.set_lon(value)?,
            b"minlat" => min.set_lat(value)?,
            b"maxlon" => max.set_lon(value)?,
            b"maxlat" => max.set_lat(value)?,
            _ => {}
        }
    }
    let mut bounds = Bounds::default();
    bounds.extend(min);
    bounds.extend(max);
    Ok(bounds)
}

struct Run<'a> {
    state: &'a mut State,
    types: EntityBits,
    out: &'a mut Output,
}

impl Run<'_> {
    fn enter(&mut self, context: Context) {
        self.state.contexts.push(context);
    }

    fn header_done(&mut self) {
        self.out.set_header(&self.state.header);
    }

    fn top_level(&mut self, element: &[u8], attributes: &Attributes) -> Result<()> {
        match element {
            b"osm" => self.enter(Context::Osm),
            b"osmChange" => {
                self.enter(Context::OsmChange);
                self.state.header.has_multiple_object_versions = true;
            }
            _ => return Err(Error::parts(&[b"Unknown top-level element: ", element])),
        }
        let options = &mut self.state.header.options;
        for (name, value) in attributes.iter() {
            match name {
                b"version" => {
                    options.set(b"version", value);
                    if value != b"0.6" {
                        return Err(Error::parts(&[b"Can not read file with version ", value]));
                    }
                }
                b"generator" => options.set(b"generator", value),
                b"upload" => options.set(b"xml_josm_upload", value),
                _ => {}
            }
        }
        if options.get("version").is_empty() {
            return Err(Error::new(
                "Can not read file without version (missing version attribute on osm element).",
            ));
        }
        Ok(())
    }

    fn start_lists(&mut self) {
        self.state.list = List::None;
        self.state.has_tags = false;
        self.state.has_others = false;
    }

    fn object(&mut self, context: Context, data: Data, attributes: &Attributes) -> Result<()> {
        let mut object = Object::new(data);
        object.set_deleted(self.state.contexts.last() == Some(&Context::Delete));
        self.enter(context);
        self.header_done();
        let item_type = object.item_type();
        if self.types.has_type(item_type) {
            self.out.start(item_type);
            self.start_lists();
            init_object(&mut object, attributes)?;
            self.state.object = Some(object);
        }
        Ok(())
    }

    fn section(&mut self, element: &str, context: Context) -> Result<()> {
        if self.state.contexts.last() != Some(&Context::OsmChange) {
            return Err(Error::new(format!(
                "<{element}> only allowed in OSM change files"
            )));
        }
        self.enter(context);
        self.header_done();
        Ok(())
    }

    fn data_level(&mut self, element: &[u8], attributes: &Attributes, section: bool) -> Result<()> {
        match element {
            b"node" => {
                let data = Data::Node(Location::default());
                return self.object(Context::Node, data, attributes);
            }
            b"way" => return self.object(Context::Way, Data::Way(Box::default()), attributes),
            b"relation" => {
                let data = Data::Relation(Box::default());
                return self.object(Context::Relation, data, attributes);
            }
            _ => {}
        }
        if section {
            return Err(Error::new(
                "create/modify/delete sections can only contain nodes, ways, and relations",
            ));
        }
        match element {
            b"changeset" => {
                self.enter(Context::Changeset);
                self.header_done();
                if self.types.has(EntityBits::CHANGESET) {
                    self.out.start(ItemType::Changeset);
                    self.start_lists();
                    self.state.changeset = Some(new_changeset(attributes)?);
                }
            }
            b"create" => self.section("create", Context::Create)?,
            b"modify" => self.section("modify", Context::Modify)?,
            b"delete" => self.section("delete", Context::Delete)?,
            b"bounds" => {
                self.enter(Context::Bounds);
                self.state.header.boxes.push(new_bounds(attributes)?);
            }
            _ => self.enter(Context::Other),
        }
        Ok(())
    }

    /// Notes that an element of the list comes next.
    fn continue_list(&mut self, list: List) {
        let state = &mut *self.state;
        if state.object.is_none() && state.changeset.is_none() {
            return;
        }
        if state.list == list {
            return;
        }
        state.list = list;
        let seen = if list == List::Tags {
            &mut state.has_tags
        } else {
            &mut state.has_others
        };
        state.is_ignored = std::mem::replace(seen, true);
        state.end_ignored_tags();
        if state.is_ignored && list == List::Others {
            state.ignored_size += 8;
        }
    }

    fn tag(&mut self, attributes: &Attributes) -> Result<()> {
        self.enter(Context::Tag);
        self.continue_list(List::Tags);
        let state = &mut *self.state;
        if state.object.is_none() && state.changeset.is_none() {
            return Ok(());
        }
        let mut key: &[u8] = b"";
        let mut text: &[u8] = b"";
        for (name, value) in attributes.iter() {
            match name {
                b"k" => key = value,
                b"v" => text = value,
                _ => {}
            }
        }
        if state.is_ignored {
            return state.ignored_tags.push(key, text);
        }
        state.tags.push(key, text)
    }

    /// A node of a way or a member of a relation.
    fn item(&mut self, context: Context, attributes: &Attributes) -> Result<()> {
        self.enter(context);
        self.continue_list(List::Others);
        let is_ignored = self.state.is_ignored;
        match self.state.object.as_mut().map(|object| &mut object.data) {
            Some(Data::Way(nodes)) => {
                let node = new_node_ref(attributes)?;
                if is_ignored {
                    self.state.ignored_size += 16;
                } else {
                    nodes.push(node);
                }
            }
            Some(Data::Relation(members)) => {
                let member = new_member(attributes)?;
                if is_ignored {
                    self.state.ignored_size += member.buffer_size();
                } else {
                    members.push(member);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn comment(&mut self, attributes: &Attributes) -> Result<()> {
        self.enter(Context::Comment);
        if let Some(changeset) = &mut self.state.changeset {
            let comment = new_comment(attributes)?;
            if !self.state.is_ignored {
                changeset.discussion.push(comment);
            }
        }
        Ok(())
    }
}

impl Handler for Run<'_> {
    fn start_element(&mut self, element: &[u8], attributes: &Attributes) -> Result<()> {
        let Some(&context) = self.state.contexts.last() else {
            return self.top_level(element, attributes);
        };
        let message = match context {
            Context::Osm | Context::OsmChange => {
                return self.data_level(element, attributes, false);
            }
            Context::Create | Context::Modify | Context::Delete => {
                return self.data_level(element, attributes, true);
            }
            Context::Node => {
                return match element {
                    b"tag" => self.tag(attributes),
                    _ => unknown_element("node", element),
                };
            }
            Context::Way => {
                return match element {
                    b"nd" => self.item(Context::Nd, attributes),
                    b"tag" => self.tag(attributes),
                    b"bbox" | b"bounds" => {
                        self.enter(Context::ObjectBounds);
                        Ok(())
                    }
                    _ => unknown_element("way", element),
                };
            }
            Context::Relation => {
                return match element {
                    b"member" => self.item(Context::Member, attributes),
                    b"tag" => self.tag(attributes),
                    b"bbox" | b"bounds" => {
                        self.enter(Context::ObjectBounds);
                        Ok(())
                    }
                    _ => unknown_element("relation", element),
                };
            }
            Context::Changeset => {
                return match element {
                    b"discussion" => {
                        self.enter(Context::Discussion);
                        self.continue_list(List::Others);
                        Ok(())
                    }
                    b"tag" => self.tag(attributes),
                    _ => unknown_element("changeset", element),
                };
            }
            Context::Discussion => {
                return match element {
                    b"comment" => self.comment(attributes),
                    _ => unknown_element("discussion", element),
                };
            }
            Context::Comment => {
                return match element {
                    b"text" => {
                        self.enter(Context::Text);
                        Ok(())
                    }
                    _ => unknown_element("comment", element),
                };
            }
            Context::Tag => "No element inside <tag> allowed",
            Context::Nd => "No element inside <nd> allowed",
            Context::Member => "No element inside <member> allowed",
            Context::Text => "No element in <text> allowed",
            Context::Bounds => "No element in <bounds> allowed",
            Context::ObjectBounds => "No element in <bbox>/<bounds> allowed",
            Context::Other => "xml file nested too deep",
        };
        Err(Error::new(message))
    }

    fn end_element(&mut self) -> Result<()> {
        match self.state.contexts.pop() {
            Some(Context::Osm | Context::OsmChange) => self.header_done(),
            Some(Context::Node | Context::Way | Context::Relation) => {
                if let Some(mut object) = self.state.object.take() {
                    object.tags = self.state.tags.take();
                    let extra = self.state.take_ignored_size();
                    self.out.push_with(Entity::Object(object), extra);
                }
            }
            Some(Context::Changeset) => {
                if let Some(mut changeset) = self.state.changeset.take() {
                    changeset.tags = self.state.tags.take();
                    let extra = self.state.take_ignored_size();
                    let changeset = Entity::Changeset(Box::new(changeset));
                    self.out.push_with(changeset, extra);
                }
            }
            Some(Context::Text) => {
                let text = std::mem::take(&mut self.state.comment_text);
                if let Some(changeset) = &mut self.state.changeset
                    && !self.state.is_ignored
                    && let Some(comment) = changeset.discussion.last_mut()
                {
                    comment.text.extend(text);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn text(&mut self, text: &[u8]) {
        if self.state.contexts.last() == Some(&Context::Text) && self.state.changeset.is_some() {
            self.state.comment_text.extend_from_slice(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::File;
    use crate::output;

    /// Reads XML and writes it in another format.
    fn convert(document: &str, format: &str) -> Result<String> {
        let mut out = Output::new(EntityBits::ALL, false);
        XmlParser::new(EntityBits::ALL).feed(document.as_bytes(), true, &mut out)?;
        let mut text = Vec::new();
        if let Some(buffer) = out.finish() {
            output::create(&File::new(b"", format.as_bytes()))?.buffer(&buffer, &mut text)?;
        }
        Ok(String::from_utf8(text).unwrap())
    }

    #[test]
    fn only_the_first_list_counts() {
        let way = "<osm version='0.6'><way id='1'><nd ref='1'/><tag k='a' v='b'/>\
                   <nd ref='2'/><tag k='c' v='d'/></way></osm>";
        let line = "w1 v0 dV c0 t i0 u Ta=b Nn1\n";
        assert_eq!(convert(way, "opl").unwrap(), line);
    }

    #[test]
    fn changes() {
        let document = "<osmChange version='0.6'><create><node id='1' version='1' lat='1' lon='2'/>\
                        </create><delete><node id='2' version='2'/></delete></osmChange>";
        let expected = "  <create>\n    <node id=\"1\" version=\"1\" lat=\"1\" lon=\"2\"/>\n  \
                        </create>\n  <delete>\n    <node id=\"2\" version=\"2\"/>\n  </delete>\n";
        assert_eq!(convert(document, "osc").unwrap(), expected);
    }

    #[test]
    fn changesets() {
        let text = " <changeset id=\"5\" created_at=\"2015-01-01T00:00:00Z\" open=\"true\" \
                    user=\"x\" uid=\"3\" min_lat=\"1\" min_lon=\"2\" max_lat=\"3\" max_lon=\"4\" \
                    num_changes=\"1\" comments_count=\"1\">\n  <tag k=\"a\" v=\"b\"/>\n  \
                    <discussion>\n   <comment uid=\"4\" user=\"y\" date=\"2015-01-02T00:00:00Z\">\n    \
                    <text>one &amp;&#xA;two</text>\n   </comment>\n  </discussion>\n </changeset>\n";
        let document = format!("<osm version='0.6'>{text}</osm>");
        assert_eq!(convert(&document, "osm").unwrap(), text);
    }

    // The messages of xml_input_format.hpp.
    #[test]
    fn errors() {
        for (document, message) in [
            ("<x/>", "Unknown top-level element: x"),
            (
                "<osm/>",
                "Can not read file without version (missing version attribute on osm element).",
            ),
            ("<osm version='0.5'/>", "Can not read file with version 0.5"),
            (
                "<osm version='0.6'><create/></osm>",
                "<create> only allowed in OSM change files",
            ),
            ("<osm version='0.6'><node id='x'/></osm>", "illegal id: 'x'"),
            (
                "<osm version='0.6'><node><nd/></node></osm>",
                "Unknown element in <node>: nd",
            ),
            (
                "<osm version='0.6'><relation><member type='x'/></relation></osm>",
                "Unknown type on relation <member>",
            ),
            (
                "<osm version='0.6'><x><y/></x></osm>",
                "xml file nested too deep",
            ),
        ] {
            let error = convert(document, "opl").unwrap_err();
            assert_eq!(error.to_string(), message);
        }
    }
}

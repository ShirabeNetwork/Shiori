//! Compile only the requested names. Table IDs point into this small
//! selector, never into a representation of the input document.
use super::{Request, Step};
use crate::{Change, Editor, ReadAt, Replacement, invalid, quote, scan::Event};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::ops::{ControlFlow, Range};
use toml_parser::{Source, lexer::TokenKind};

type Id = usize;
const ROOT: Id = 0;

#[derive(Default)]
struct Table {
    edges: HashMap<String, Edge>,
    // Byte before the next header, or EOF for the last section.
    end: Option<u64>,
    // A dotted key defines its parent, which cannot be re-opened.
    dotted_in: Option<Id>,
    inline: Option<(u64, bool)>,
    parent: Id,
    depth: usize,
}

enum Edge {
    Field(usize),
    Table(Id),
    Array {
        rows: HashMap<usize, Id>,
        next: usize,
        active: Option<Id>,
    },
}

struct Target {
    request: Request,
    table: Id,
    // Any selected row in the path has to exist before we can add a key.
    last_row: Option<Id>,
    span: Option<Range<u64>>,
}

#[derive(Default)]
struct Selectors {
    tables: Vec<Table>,
    targets: Vec<Target>,
}

pub(super) fn bare(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn spelling(key: &str) -> Cow<'_, str> {
    if bare(key) {
        Cow::Borrowed(key)
    } else {
        Cow::Owned(quote(key))
    }
}

// Ordinary bare keys do not allocate. For quoted or dotted paths use the
// TOML lexer so a dot or escaped quote inside a name remains data.
fn parts(raw: &str, mut visit: impl FnMut(&str, bool) -> io::Result<()>) -> io::Result<()> {
    if bare(raw) {
        return visit(raw, true);
    }
    let source = Source::new(raw);
    let mut tokens = source.lex().filter(|t| t.kind() != TokenKind::Whitespace);
    loop {
        let token = tokens
            .next()
            .ok_or_else(|| invalid("missing key component"))?;
        if !matches!(
            token.kind(),
            TokenKind::Atom | TokenKind::LiteralString | TokenKind::BasicString
        ) {
            return Err(invalid("invalid key component"));
        }
        let mut name = Cow::Borrowed("");
        let mut error = None;
        source
            .get(token)
            .ok_or_else(|| invalid("invalid key span"))?
            .decode_key(&mut name, &mut error);
        if error.is_some() {
            return Err(invalid("invalid TOML key"));
        }
        match tokens.next().map(|t| t.kind()) {
            Some(TokenKind::Dot) => visit(&name, false)?,
            Some(TokenKind::Eof) => return visit(&name, true),
            _ => return Err(invalid("expected dot between key components")),
        }
    }
}

fn conflict() -> io::Error {
    invalid("batch path conflicts with a value, table or array of tables")
}

impl Selectors {
    fn compile(requests: Vec<Request>) -> io::Result<Self> {
        let mut plan = Self {
            tables: vec![Table::default()],
            targets: Vec::with_capacity(requests.len()),
        };
        for request in requests {
            let mut table = ROOT;
            let mut last_row = None;
            for step in &request.path {
                table = plan.child(table, step)?;
                if step.row.is_some() {
                    last_row = Some(table);
                }
            }
            let edge = Edge::Field(plan.targets.len());
            if plan.tables[table]
                .edges
                .insert(request.key.clone(), edge)
                .is_some()
            {
                return Err(invalid("duplicate or conflicting batch path"));
            }
            plan.targets.push(Target {
                request,
                table,
                last_row,
                span: None,
            });
        }
        Ok(plan)
    }

    fn child(&mut self, parent: Id, step: &Step) -> io::Result<Id> {
        let fresh = self.tables.len();
        let depth = self.tables[parent].depth + 1;
        let edge = self.tables[parent]
            .edges
            .entry(step.name.clone())
            .or_insert_with(|| {
                if step.row.is_some() {
                    Edge::Array {
                        rows: HashMap::new(),
                        next: 0,
                        active: None,
                    }
                } else {
                    Edge::Table(fresh)
                }
            });
        let id = match (edge, step.row) {
            (Edge::Table(id), None) => *id,
            (Edge::Array { rows, .. }, Some(index)) => *rows.entry(index).or_insert(fresh),
            _ => return Err(conflict()),
        };
        if id == fresh {
            self.tables.push(Table {
                depth,
                parent,
                ..Default::default()
            });
        }
        Ok(id)
    }

    fn header(&mut self, raw: &str) -> io::Result<Option<Id>> {
        let array = raw.starts_with("[[");
        let body = if array {
            raw.strip_prefix("[[").and_then(|v| v.strip_suffix("]]"))
        } else {
            raw.strip_prefix('[').and_then(|v| v.strip_suffix(']'))
        }
        .ok_or_else(|| invalid("invalid TOML table header"))?;
        let mut cursor = Some(ROOT);
        parts(body, |key, last| {
            let Some(id) = cursor else {
                return Ok(());
            };
            cursor = match self.tables[id].edges.get_mut(key) {
                None => None,
                Some(Edge::Field(_)) => return Err(conflict()),
                Some(Edge::Table(_)) if last && array => {
                    return Err(invalid("use .at(index) to select an array of tables"));
                }
                Some(Edge::Table(child)) => Some(*child),
                Some(Edge::Array { rows, next, active }) => {
                    if last {
                        if !array {
                            return Err(conflict());
                        }
                        *active = rows.get(next).copied();
                        *next += 1;
                    }
                    *active
                }
            };
            Ok(())
        })?;
        if let Some(id) = cursor
            && (self.tables[id].end.is_some() || self.tables[id].dotted_in.is_some())
        {
            return Err(invalid("duplicate or re-opened target table"));
        }
        Ok(cursor)
    }

    fn assignment(
        &mut self,
        editor: &Editor<impl ReadAt>,
        table: Id,
        raw: &str,
        span: Range<u64>,
        nesting: usize,
    ) -> io::Result<()> {
        let mut cursor = Some(table);
        parts(raw, |key, last| {
            let Some(id) = cursor else {
                return Ok(());
            };
            match self.tables[id].edges.get(key) {
                None => cursor = None,
                Some(Edge::Field(index)) if last => {
                    if self.targets[*index].span.replace(span.clone()).is_some() {
                        return Err(invalid("duplicate target assignment"));
                    }
                }
                Some(Edge::Table(child)) if last => {
                    let child = *child;
                    let node = &self.tables[child];
                    if node.inline.is_some() || node.end.is_some() || node.dotted_in.is_some() {
                        return Err(conflict());
                    }
                    if nesting >= 64 {
                        return Err(invalid("inline table path exceeds 64 levels"));
                    }
                    let anchor = editor.inline_fields(span.clone(), |key, value| {
                        self.assignment(editor, child, key, value, nesting + 1)
                    })?;
                    self.tables[child].inline = Some(anchor);
                }
                Some(Edge::Array { .. }) if last => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        ".at() selects [[table]] rows, not inline arrays",
                    ));
                }
                Some(Edge::Table(child)) if !last => {
                    let child = *child;
                    self.tables[child].dotted_in = Some(table);
                    cursor = Some(child);
                }
                _ => return Err(conflict()),
            }
            Ok(())
        })
    }

    fn scan(
        &mut self,
        editor: &Editor<impl ReadAt>,
        cache: &mut Option<super::RowIndex>,
    ) -> io::Result<()> {
        if self.tables[ROOT].edges.len() == 1
            && let Some((name, Edge::Array { rows, .. })) = self.tables[ROOT].edges.iter().next()
            && bare(name)
            && editor.source_len() >= 1024 * 1024
            && let Some(windows) =
                super::parallel::windows(editor, name, rows.keys().copied().collect(), cache)?
        {
            for window in windows {
                let Some(Edge::Array { next, .. }) = self.tables[ROOT].edges.values_mut().next()
                else {
                    unreachable!()
                };
                *next = window.first;
                self.scan_range(editor, window.range, None)?;
            }
            return editor.unchanged();
        }
        *cache = None;
        self.scan_range(editor, 0..editor.source_len(), Some(ROOT))?;
        editor.unchanged()
    }

    fn scan_range(
        &mut self,
        editor: &Editor<impl ReadAt>,
        range: Range<u64>,
        mut current: Option<Id>,
    ) -> io::Result<()> {
        let end = range.end;
        editor.range_events(range, |event| {
            match event {
                Event::Header { raw, line_start } => {
                    if let Some(id) = current {
                        self.tables[id].end = Some(line_start);
                    }
                    current = self.header(raw)?;
                }
                Event::Assignment(a) => {
                    if let Some(id) = current {
                        self.assignment(editor, id, a.key, a.value, 0)?;
                    }
                }
            }
            Ok(ControlFlow::Continue(()))
        })?;
        if let Some(id) = current {
            self.tables[id].end = Some(end);
        }
        Ok(())
    }
}

fn path(steps: &[Step]) -> String {
    steps
        .iter()
        .map(|s| spelling(&s.name))
        .collect::<Vec<_>>()
        .join(".")
}

fn newline(editor: &Editor<impl ReadAt>) -> io::Result<&'static str> {
    let mut sample = [0; 4096];
    let len = editor.source_len().min(sample.len() as u64) as usize;
    editor.read_at(0, &mut sample[..len])?;
    if let Some(i) = memchr::memchr(b'\n', &sample[..len])
        && i > 0
        && sample[i - 1] == b'\r'
    {
        return Ok("\r\n");
    }
    Ok("\n")
}

fn needs_newline(editor: &Editor<impl ReadAt>, at: u64) -> io::Result<bool> {
    if at == 0 {
        return Ok(false);
    }
    if at == 3 {
        let mut bom = [0; 3];
        editor.read_at(0, &mut bom)?;
        if bom == *b"\xef\xbb\xbf" {
            return Ok(false);
        }
    }
    let mut byte = [0; 1];
    editor.read_at(at - 1, &mut byte)?;
    Ok(byte[0] != b'\n')
}

pub(super) fn resolve(
    editor: &Editor<impl ReadAt>,
    requests: Vec<Request>,
    cache: &mut Option<super::RowIndex>,
) -> io::Result<Vec<Change>> {
    let mut selectors = Selectors::compile(requests)?;
    selectors.scan(editor, cache)?;
    let Selectors { tables, targets } = selectors;
    let mut changes = Vec::with_capacity(targets.len());
    let mut insertions = BTreeMap::<u64, String>::new();
    let mut new_tables = Vec::<String>::new();
    let mut headings = HashMap::<Id, usize>::new();
    let mut eol = None;
    for Target {
        request,
        table,
        last_row,
        span,
    } in targets
    {
        if let Some(original) = span {
            // Bound comparison storage even for multi-GiB string values.
            let mut sample = [0; 4096];
            let len = original.end - original.start;
            let old = if len <= sample.len() as u64 {
                let buf = &mut sample[..len as usize];
                editor.read_at(original.start, buf)?;
                std::str::from_utf8(buf).ok()
            } else {
                None
            };
            if let Some(text) = request.value.render(old) {
                changes.push(Change {
                    original,
                    replacement: Replacement::Text(text),
                });
            }
            continue;
        }
        let newline = match eol {
            Some(s) => s,
            None => *eol.insert(newline(editor)?),
        };
        if let Some(id) = last_row
            && tables[id].end.is_none()
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "array-of-tables element does not exist",
            ));
        }
        let section = &tables[table];
        // Under an inline table, a dotted definition or a selected row, the
        // new value must stay inside the corresponding original context.
        let mut anchor = section.dotted_in.unwrap_or(table);
        while anchor != ROOT && tables[anchor].end.is_none() && tables[anchor].inline.is_none() {
            anchor = tables[anchor].parent;
        }
        let base = &tables[anchor];
        let mut inline = false;
        let (output, depth) = if let Some((at, populated)) = base.inline {
            inline = true;
            let output = insertions.entry(at).or_default();
            if populated || !output.is_empty() {
                output.push_str(", ");
            }
            (output, base.depth)
        } else if anchor == table || section.dotted_in.is_some() || last_row.is_some() {
            let at = base.end.ok_or_else(conflict)?;
            (insertions.entry(at).or_default(), base.depth)
        } else {
            let pos = *headings.entry(table).or_insert_with(|| {
                new_tables.push(format!("[{}]{newline}", path(&request.path)));
                new_tables.len() - 1
            });
            (&mut new_tables[pos], section.depth)
        };
        if depth < request.path.len() {
            output.push_str(&path(&request.path[depth..]));
            output.push('.');
        }
        output.push_str(&spelling(&request.key));
        output.push_str(" = ");
        output.push_str(
            &request
                .value
                .render(None)
                .expect("a new literal always has text"),
        );
        if !inline {
            output.push_str(newline);
        }
    }
    if !new_tables.is_empty() {
        let tail = insertions.entry(editor.source_len()).or_default();
        for table in new_tables {
            tail.push_str(&table);
        }
    }
    for (at, mut text) in insertions {
        if at == editor.source_len() && needs_newline(editor, at)? {
            text.insert_str(0, eol.unwrap());
        }
        changes.push(Change {
            original: at..at,
            replacement: Replacement::Text(text),
        });
    }
    Ok(changes)
}

//! The space map: a squarified treemap of a drive's directory tree,
//! drawn into a pixel buffer (docs/design/README.md, "空间分布").
//!
//! Only what is visible is laid out: the children of the folder in focus,
//! then their children and so on, breadth first, down to [`Params::depth`]
//! levels, until blocks get smaller than [`Params::min_area`] (merged into
//! one "other" block per folder) or [`Params::max_blocks`] is reached. A
//! drive with hundreds of thousands of folders therefore costs about as
//! much as a few thousand blocks.
//!
//! A block is coloured by the kind of file that takes most of its space
//! (videos, images, ...). Where a cleaning rule starts, the block gets an
//! outline and a corner mark; a folder at the deepest level shown that has
//! more inside gets a light stripe texture.
//!
//! The blocks are drawn into one image, so the window composes a single
//! picture. Hovering only moves an outline on top of it; the image is
//! drawn again only when the focus, the size, the levels or the theme
//! change.
//!
//! Nothing here touches the UI or the file system, so it is tested on its
//! own.

use std::collections::VecDeque;

use diskmate_scan::{DirTree, KindSizes, NodeId, KIND_COUNT};

/// Rectangle in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }

    fn area(&self) -> f32 {
        self.w * self.h
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }

    /// Shrinks by `left`/`right` horizontally and `top`/`bottom` vertically.
    fn inset(&self, left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect {
            x: self.x + left,
            y: self.y + top,
            w: (self.w - left - right).max(0.0),
            h: (self.h - top - bottom).max(0.0),
        }
    }
}

/// Lays out `sizes` (largest first, all above zero) in `area` with the
/// squarified algorithm of Bruls, Huizing and van Wijk: items fill one row
/// at a time along the shorter side, and a row ends when adding the next
/// item would make its blocks less square. Returns one rectangle per size,
/// in the same order, together covering `area`.
pub fn squarify(sizes: &[f64], area: Rect) -> Vec<Rect> {
    let total: f64 = sizes.iter().sum();
    if sizes.is_empty() || total <= 0.0 || area.w <= 0.0 || area.h <= 0.0 {
        return vec![Rect::new(area.x, area.y, 0.0, 0.0); sizes.len()];
    }
    let (mut x, mut y) = (area.x as f64, area.y as f64);
    let (mut w, mut h) = (area.w as f64, area.h as f64);
    let scale = w * h / total;
    let mut out = Vec::with_capacity(sizes.len());
    let mut start = 0;
    while start < sizes.len() {
        let side = w.min(h).max(f64::MIN_POSITIVE);
        // Worst aspect ratio of a row holding sizes[start..end].
        let worst = |sum: f64, largest: f64, smallest: f64| {
            let s = sum * scale;
            let side2 = side * side;
            (side2 * largest * scale / (s * s)).max(s * s / (side2 * smallest * scale))
        };
        let mut end = start + 1;
        let mut sum = sizes[start];
        let mut best = worst(sum, sizes[start], sizes[start]);
        while end < sizes.len() {
            let next = worst(sum + sizes[end], sizes[start], sizes[end]);
            if next > best {
                break;
            }
            best = next;
            sum += sizes[end];
            end += 1;
        }
        let thick = if end == sizes.len() {
            // The last row takes what is left, so rounding never leaves a gap.
            if w >= h {
                w
            } else {
                h
            }
        } else {
            sum * scale / side
        };
        let mut offset = 0.0;
        for (i, size) in sizes[start..end].iter().enumerate() {
            let len = if end - start == i + 1 {
                side - offset
            } else {
                size * scale / thick
            };
            let rect = if w >= h {
                Rect::new(x as f32, (y + offset) as f32, thick as f32, len as f32)
            } else {
                Rect::new((x + offset) as f32, y as f32, len as f32, thick as f32)
            };
            out.push(rect);
            offset += len;
        }
        if w >= h {
            x += thick;
            w -= thick;
        } else {
            y += thick;
            h -= thick;
        }
        start = end;
    }
    out
}

/// No rule matched this node.
pub const NO_CLASS: u32 = u32::MAX;

/// No kind of file known (no files, or a scan that did not record kinds).
pub const NO_KIND: u8 = u8::MAX;

/// The index of the kind that takes most space in `kinds`, or
/// [`NO_KIND`].
pub fn kind_of(kinds: &KindSizes) -> u8 {
    kinds.dominant().map_or(NO_KIND, |k| k as u8)
}

/// The kind that takes most space in every node's subtree, from the space
/// of each node's own files. Empty when the tree has no kinds.
pub fn dominant_kinds(tree: &DirTree) -> Vec<u8> {
    if !tree.has_kinds() {
        return Vec::new();
    }
    let mut totals: Vec<KindSizes> = tree.ids().map(|id| tree.kinds(id)).collect();
    // Children come after their parents: walking backwards finishes every
    // subtree before it is added to its parent.
    for (i, node) in tree.nodes().iter().enumerate().skip(1).rev() {
        if let Some(parent) = node.parent {
            let own = totals[i];
            totals[parent.index()].merge(&own);
        }
    }
    totals.iter().map(kind_of).collect()
}

/// Space of every kind in folder `dir` and all folders inside it, for the
/// details of one folder.
pub fn subtree_kinds(tree: &DirTree, dir: NodeId) -> KindSizes {
    let mut total = KindSizes::default();
    let mut stack = vec![dir];
    while let Some(id) = stack.pop() {
        total.merge(&tree.kinds(id));
        stack.extend(tree.node(id).children.iter().copied());
    }
    total
}

/// What a block stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A folder.
    Dir(NodeId),
    /// The files directly inside a folder, as one block.
    Files { dir: NodeId, count: u64 },
    /// One file of the folder in focus (see [`FocusFile`]).
    File { dir: NodeId, file: usize },
    /// Items of a folder too small to show, merged.
    Other { dir: NodeId, count: usize },
}

/// A file of the folder in focus, listed separately so that large files
/// get their own block.
#[derive(Debug, Clone, PartialEq)]
pub struct FocusFile {
    pub name: String,
    /// Length of the file.
    pub size: u64,
    /// Its share of the folder's on-disk size, which sets its area.
    pub area: u64,
    /// Rule class of the file itself, or [`NO_CLASS`] to use the folder's.
    pub class: u32,
    /// Index of its [`diskmate_scan::FileKind`].
    pub file_kind: u8,
    /// Last change, in milliseconds since 1970, if known.
    pub modified_ms: Option<u64>,
}

/// One rectangle of the map.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// Where it is drawn, gaps already taken off.
    pub rect: Rect,
    /// 1 for the children of the folder in focus.
    pub depth: u16,
    /// Index of the enclosing block, `None` at depth 1.
    pub parent: Option<usize>,
    pub kind: Kind,
    /// On-disk size it stands for.
    pub size: u64,
    /// Rule class (index into the classes of the map), or [`NO_CLASS`].
    pub class: u32,
    /// A cleaning rule starts here: the enclosing block (or the folder in
    /// focus) is not covered by the same rule.
    pub rule_start: bool,
    /// Kind of the files taking most of its space, or [`NO_KIND`].
    pub file_kind: u8,
    /// Its name is drawn in a strip along the top, above its children.
    pub header: bool,
    /// Big enough for its name and size.
    pub label: bool,
    /// Folders inside it are laid out.
    pub nested: bool,
    /// A folder at the deepest level shown with more inside: drawn with a
    /// texture; clicking it goes in.
    pub more: bool,
}

impl Block {
    /// Whether going into it shows what is inside.
    pub fn enterable(&self, tree: &DirTree) -> bool {
        match self.kind {
            Kind::Dir(id) => enterable(tree, id),
            _ => false,
        }
    }
}

/// Whether folder `id` has anything to show inside.
pub fn enterable(tree: &DirTree, id: NodeId) -> bool {
    let node = tree.node(id);
    node.total.allocated > 0 && (!node.children.is_empty() || node.own.files > 0)
}

/// The folders from the focus down to block `i`: those of its enclosing
/// blocks, then its own if it is a folder.
pub fn path_to(blocks: &[Block], mut i: usize) -> Vec<NodeId> {
    let mut path = Vec::new();
    loop {
        if let Kind::Dir(id) = blocks[i].kind {
            path.push(id);
        }
        match blocks[i].parent {
            Some(parent) => i = parent,
            None => break,
        }
    }
    path.reverse();
    path
}

/// Sizes of the map, in logical pixels.
#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// Levels shown below the folder in focus, 1 to 5.
    pub depth: u16,
    /// Blocks smaller than this are merged into "other".
    pub min_area: f32,
    /// Gap between blocks at depth 1, and below.
    pub gap_top: f32,
    pub gap: f32,
    /// Padding inside a folder around its children.
    pub pad: f32,
    /// Height of the name strip of a folder.
    pub header: f32,
    /// A folder needs this size for a name strip.
    pub header_min_w: f32,
    pub header_min_h: f32,
    /// A block needs this size for its name and size (two lines).
    pub label_min_w: f32,
    pub label_min_h: f32,
    /// A folder needs this size for its children to be drawn.
    pub nest_min: f32,
    /// At most this many blocks.
    pub max_blocks: usize,
}

/// A folder holding at least this share of its parent's space does not
/// count as a level of its own.
const LONE_SHARE: f64 = 0.9;

/// Levels the map shows unless the user picks others.
pub const DEFAULT_DEPTH: u16 = 2;
/// Most levels the map shows.
pub const MAX_DEPTH: u16 = 5;

impl Default for Params {
    fn default() -> Self {
        Params {
            depth: DEFAULT_DEPTH,
            min_area: 160.0,
            gap_top: 4.0,
            gap: 2.0,
            pad: 3.0,
            header: 22.0,
            header_min_w: 72.0,
            header_min_h: 48.0,
            label_min_w: 64.0,
            label_min_h: 38.0,
            nest_min: 24.0,
            max_blocks: 40_000,
        }
    }
}

/// The colours of a drive's nodes: rule class and main kind of file.
#[derive(Debug, Clone, Copy)]
pub struct Colours<'a> {
    /// Rule class of every node (see [`classify`]).
    pub classes: &'a [u32],
    /// Main kind of every node's subtree (see [`dominant_kinds`]); may be
    /// empty.
    pub kinds: &'a [u8],
}

impl Colours<'_> {
    pub fn class(&self, id: NodeId) -> u32 {
        self.classes.get(id.index()).copied().unwrap_or(NO_CLASS)
    }

    pub fn kind(&self, id: NodeId) -> u8 {
        self.kinds.get(id.index()).copied().unwrap_or(NO_KIND)
    }
}

/// An item inside a folder: a subfolder, its files, or several small
/// items merged.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub kind: Kind,
    pub size: u64,
    pub class: u32,
    /// Kind of the files taking most of its space, or [`NO_KIND`].
    pub file_kind: u8,
}

/// The items inside folder `dir`: its subfolders and its own files (one
/// block, or one per file for the folder in focus), largest first, empty
/// ones left out, those smaller than `min_size` merged into one. `class` is
/// the folder's rule class.
pub fn items(
    tree: &DirTree,
    dir: NodeId,
    colours: &Colours,
    class: u32,
    files: Option<&[FocusFile]>,
    min_size: f64,
) -> Vec<Item> {
    let node = tree.node(dir);
    let mut items: Vec<Item> = node
        .children
        .iter()
        .map(|&child| Item {
            kind: Kind::Dir(child),
            size: tree.node(child).total.allocated,
            class: colours.class(child),
            file_kind: colours.kind(child),
        })
        .collect();
    match files {
        Some(files) => items.extend(files.iter().enumerate().map(|(i, f)| Item {
            kind: Kind::File { dir, file: i },
            size: f.area,
            class: if f.class == NO_CLASS { class } else { f.class },
            file_kind: f.file_kind,
        })),
        None => items.push(Item {
            kind: Kind::Files {
                dir,
                count: node.own.files,
            },
            size: node.own.allocated,
            class,
            file_kind: kind_of(&tree.kinds(dir)),
        }),
    }
    items.retain(|i| i.size > 0);
    items.sort_by_key(|i| std::cmp::Reverse(i.size));
    let small = items.partition_point(|i| i.size as f64 >= min_size);
    if items.len() - small > 1 {
        let rest = items.split_off(small);
        // The kind with the most space among the merged items.
        let mut by_kind = [0u64; KIND_COUNT];
        for item in &rest {
            if let Some(slot) = by_kind.get_mut(usize::from(item.file_kind)) {
                *slot += item.size;
            }
        }
        let file_kind = (0..KIND_COUNT)
            .filter(|&k| by_kind[k] > 0)
            .max_by_key(|&k| (by_kind[k], std::cmp::Reverse(k)))
            .map_or(NO_KIND, |k| k as u8);
        items.push(Item {
            kind: Kind::Other {
                dir,
                count: rest.len(),
            },
            size: rest.iter().map(|i| i.size).sum(),
            // Covered like the folder, so that it does not look like a
            // hole in a covered one.
            class,
            file_kind,
        });
        // The merged block may be larger than the smallest shown one.
        items.sort_by_key(|i| std::cmp::Reverse(i.size));
    }
    items
}

/// Lays out the inside of folder `focus` in `area`. `files` lists the
/// focus folder's own files when they should get a block each.
pub fn layout(
    tree: &DirTree,
    focus: NodeId,
    colours: &Colours,
    files: Option<&[FocusFile]>,
    area: Rect,
    p: &Params,
) -> Vec<Block> {
    let mut blocks = Vec::new();
    let max_depth = p.depth.clamp(1, MAX_DEPTH);
    // Folders waiting for their children: (folder, area, depth of the
    // children, levels used above them, enclosing block, class).
    let mut queue = VecDeque::new();
    queue.push_back((focus, area, 1u16, 0u16, None, colours.class(focus), files));
    while let Some((dir, area, depth, used_levels, parent, class, files)) = queue.pop_front() {
        let total = tree.node(dir).total.allocated;
        if total == 0 || area.area() <= 0.0 {
            continue;
        }
        // Bytes per square pixel, from the folder's real size, so that the
        // sizes of the blocks stay comparable across folders.
        let min_size = p.min_area as f64 * total as f64 / area.area() as f64;
        let items = items(tree, dir, colours, class, files, min_size);
        let sizes: Vec<f64> = items.iter().map(|i| i.size as f64).collect();
        // Items cover all of the folder's size except what rounding lost.
        let used: f64 = sizes.iter().sum();
        let share = (used / total as f64).clamp(0.0, 1.0) as f32;
        let fill = if area.w >= area.h {
            Rect::new(area.x, area.y, area.w * share, area.h)
        } else {
            Rect::new(area.x, area.y, area.w, area.h * share)
        };
        let gap = if depth == 1 { p.gap_top } else { p.gap };
        // A folder that is almost all one folder (`Users`, nearly all
        // `alex`) does not use up a level: it is drawn, and that folder's
        // children still are.
        let lone = items.first().is_some_and(|first| {
            matches!(first.kind, Kind::Dir(_)) && first.size as f64 >= total as f64 * LONE_SHARE
        });
        let level = used_levels + u16::from(!lone);
        for (item, rect) in items.into_iter().zip(squarify(&sizes, fill)) {
            if blocks.len() >= p.max_blocks {
                return blocks;
            }
            let rect = rect.inset(gap / 2.0, gap / 2.0, gap / 2.0, gap / 2.0);
            if rect.w < 1.0 || rect.h < 1.0 {
                continue;
            }
            let dir_id = match item.kind {
                Kind::Dir(id) => Some(id),
                _ => None,
            };
            let room = rect.w >= p.nest_min && rect.h >= p.nest_min;
            let nested = dir_id.is_some() && level < max_depth && room;
            let header = nested && rect.w >= p.header_min_w && rect.h >= p.header_min_h;
            // Without a name strip, the children of a folder start right
            // at its top, where its name would go.
            let label = rect.w >= p.label_min_w && (header || (!nested && rect.h >= p.label_min_h));
            let more = !nested && dir_id.is_some_and(|id| enterable(tree, id));
            let index = blocks.len();
            if let (true, Some(child)) = (nested, dir_id) {
                let top = if header { p.header } else { p.pad };
                let inner = rect.inset(p.pad, top, p.pad, p.pad);
                queue.push_back((
                    child,
                    inner,
                    depth + 1,
                    level,
                    Some(index),
                    item.class,
                    None,
                ));
            }
            blocks.push(Block {
                rect,
                depth,
                parent,
                kind: item.kind,
                size: item.size,
                class: item.class,
                rule_start: item.class != NO_CLASS && item.class != class,
                file_kind: item.file_kind,
                header,
                label,
                nested,
                more,
            });
        }
    }
    blocks
}

/// The deepest block at `(x, y)`.
pub fn hit(blocks: &[Block], x: f32, y: f32) -> Option<usize> {
    // Children come after their parents and lie inside them.
    blocks.iter().rposition(|b| b.rect.contains(x, y))
}

/// The block at depth 1 that holds block `i`.
#[cfg(test)]
fn top_level(blocks: &[Block], mut i: usize) -> usize {
    while let Some(parent) = blocks[i].parent {
        i = parent;
    }
    i
}

/// Rule class of every node: `marks` gives the class of the folders that
/// rules match (node index, class; the first mark of a node wins), and
/// every folder inside a matched one takes its class unless it has its
/// own.
pub fn classify(tree: &DirTree, marks: &[(usize, u32)]) -> Vec<u32> {
    let mut classes = vec![NO_CLASS; tree.len()];
    for &(node, class) in marks {
        if let Some(slot) = classes.get_mut(node) {
            if *slot == NO_CLASS {
                *slot = class;
            }
        }
    }
    // Parents come before their children.
    for (i, node) in tree.nodes().iter().enumerate() {
        if classes[i] == NO_CLASS {
            if let Some(parent) = node.parent {
                classes[i] = classes[parent.index()];
            }
        }
    }
    classes
}

/// Width of `text` in logical pixels at the size of the map's names
/// (Segoe UI 12 px, semibold), estimated per character: wide (CJK) ones
/// count as 12.5, narrow Latin letters less. Errs on the wide side, so
/// that what is drawn fits.
pub fn text_width(text: &str) -> f32 {
    text.chars()
        .map(|c| match c {
            'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | ' ' | '(' | ')'
            | '[' | ']' | 't' | 'f' | 'r' => 4.2,
            'm' | 'w' | 'M' | 'W' | '@' | '%' => 10.5,
            'A'..='Z' => 8.2,
            c if c.is_ascii() => 7.0,
            // Latin and Greek letters with accents.
            c if (c as u32) < 0x0500 => 7.4,
            _ => 12.5,
        })
        .sum()
}

/// `text` as it fits in `width` pixels: whole, or its start and end with
/// "…" between (`npm-cache…sha512`), so that both ends stay readable.
/// `None` when fewer than `min_chars` characters would be left.
pub fn fit_middle(text: &str, width: f32, min_chars: usize) -> Option<String> {
    if text_width(text) <= width {
        return Some(text.to_string());
    }
    let chars: Vec<char> = text.chars().collect();
    let room = width - text_width("…");
    // Keep about 60 % at the start and the rest at the end.
    let (mut head, mut tail) = (0usize, 0usize);
    let mut used = 0.0;
    loop {
        let take_head = head <= tail * 3 / 2 + 1;
        let next = if take_head {
            chars.get(head)
        } else {
            chars.get(chars.len() - 1 - tail)
        };
        let Some(&c) = next else { break };
        let w = text_width(&c.to_string());
        if used + w > room || head + tail >= chars.len() {
            break;
        }
        used += w;
        if take_head {
            head += 1;
        } else {
            tail += 1;
        }
    }
    if head + tail < min_chars {
        return None;
    }
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    Some(format!("{start}…{end}"))
}

/// Colours of the map for one theme: the card behind it, a colour per
/// kind of file, and the colour that marks what a cleaning rule covers.
/// The kind colours are the same as `Theme.kind` in theme.slint.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub card: [u8; 3],
    pub neutral: [u8; 3],
    pub kinds: [[u8; 3]; KIND_COUNT],
    pub cleanable: [u8; 3],
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        if dark {
            Palette {
                dark,
                card: [0x1E, 0x20, 0x26],
                neutral: [0x7A, 0x80, 0x8C],
                kinds: [
                    [0xF0, 0x62, 0x92], // video
                    [0x4F, 0xC3, 0xF7], // images
                    [0xB3, 0x9D, 0xDB], // audio
                    [0xFF, 0xB7, 0x4D], // archives and disk images
                    [0xE5, 0x73, 0x73], // installers
                    [0x90, 0xA4, 0xAE], // programs
                    [0x4D, 0xB6, 0xAC], // caches and temporary files
                    [0xDC, 0xE7, 0x75], // documents
                    [0x7A, 0x80, 0x8C], // other
                ],
                cleanable: [0x6C, 0xCB, 0x5F],
            }
        } else {
            Palette {
                dark,
                card: [0xFF, 0xFF, 0xFF],
                neutral: [0x8A, 0x90, 0x9B],
                kinds: [
                    [0xC2, 0x18, 0x5B],
                    [0x02, 0x77, 0xBD],
                    [0x8E, 0x24, 0xAA],
                    [0xB2, 0x6A, 0x00],
                    [0xC6, 0x28, 0x28],
                    [0x54, 0x6E, 0x7A],
                    [0x00, 0x79, 0x6B],
                    [0x9E, 0x9D, 0x24],
                    [0x8A, 0x90, 0x9B],
                ],
                cleanable: [0x0F, 0x7B, 0x0F],
            }
        }
    }

    /// Fill of a block: the colour of its kind (or the neutral one) mixed
    /// into the card colour, a little stronger at each level so that the
    /// nesting stays readable. Never so strong that text on it gets hard
    /// to read (see the tests).
    pub fn fill(&self, kind: u8, depth: u16) -> [u8; 3] {
        let k = f32::from(depth.clamp(1, 4) - 1);
        let known = usize::from(kind) < KIND_COUNT - 1;
        let colour = self
            .kinds
            .get(usize::from(kind))
            .copied()
            .unwrap_or(self.neutral);
        let percent = match (known, self.dark) {
            (true, true) => 26.0 + 4.0 * k,
            (true, false) => 21.0 + 5.0 * k,
            (false, true) => 13.0 + 4.0 * k,
            (false, false) => 10.0 + 4.0 * k,
        };
        mix(self.card, colour, percent / 100.0)
    }

    /// The light stripes on a folder with more inside.
    pub fn stripe(&self, fill: [u8; 3]) -> [u8; 3] {
        if self.dark {
            mix(fill, [0xFF, 0xFF, 0xFF], 0.035)
        } else {
            mix(fill, [0xFF, 0xFF, 0xFF], 0.35)
        }
    }
}

fn mix(base: [u8; 3], over: [u8; 3], amount: f32) -> [u8; 3] {
    let channel = |i: usize| {
        let b = f32::from(base[i]);
        (b + (f32::from(over[i]) - b) * amount).round() as u8
    };
    [channel(0), channel(1), channel(2)]
}

/// An RGBA image, row by row.
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Width of the outline where a cleaning rule starts, and the size of its
/// corner mark, in logical pixels.
const RULE_OUTLINE: f32 = 2.0;
const RULE_MARK: f32 = 11.0;
/// Period of the stripes on folders with more inside, logical pixels.
const STRIPE: f32 = 8.0;

/// Draws `blocks` at `scale` physical pixels per logical pixel into an
/// image of `width` by `height` physical pixels.
pub fn render(blocks: &[Block], width: u32, height: u32, scale: f32, palette: &Palette) -> Pixels {
    let mut pixels = Pixels {
        width,
        height,
        rgba: [palette.card[0], palette.card[1], palette.card[2], 255]
            .repeat(width as usize * height as usize),
    };
    for block in blocks {
        let colour = palette.fill(block.file_kind, block.depth);
        let r = block.rect;
        let radius = if block.depth == 1 {
            6.0
        } else if r.w > 16.0 && r.h > 16.0 {
            3.0
        } else {
            1.0
        };
        let stripe = block.more.then(|| palette.stripe(colour));
        let marked = block.rule_start && r.w >= 8.0 && r.h >= 8.0;
        if marked {
            fill_rounded(
                &mut pixels,
                r,
                scale,
                radius * scale,
                palette.cleanable,
                None,
            );
            let inner = r.inset(RULE_OUTLINE, RULE_OUTLINE, RULE_OUTLINE, RULE_OUTLINE);
            let inner_radius = (radius - RULE_OUTLINE).max(1.0);
            fill_rounded(
                &mut pixels,
                inner,
                scale,
                inner_radius * scale,
                colour,
                stripe,
            );
            corner_mark(&mut pixels, r, scale, palette.cleanable);
        } else {
            fill_rounded(&mut pixels, r, scale, radius * scale, colour, stripe);
        }
    }
    pixels
}

/// A triangle in the top right corner of `r`.
fn corner_mark(pixels: &mut Pixels, r: Rect, scale: f32, colour: [u8; 3]) {
    let size = (RULE_MARK.min(r.w / 3.0).min(r.h / 3.0) * scale).round() as i64;
    let right = (((r.x + r.w) * scale).round() as i64).min(i64::from(pixels.width));
    let top = ((r.y * scale).round() as i64).max(0);
    let pixel = [colour[0], colour[1], colour[2], 255];
    let stride = pixels.width as usize * 4;
    for dy in 0..size {
        let y = top + dy;
        if y >= i64::from(pixels.height) {
            break;
        }
        for x in (right - size + dy).max(0)..right {
            let at = y as usize * stride + x as usize * 4;
            pixels.rgba[at..at + 4].copy_from_slice(&pixel);
        }
    }
}

/// Fills a rectangle (logical pixels) with rounded corners; with `stripe`,
/// diagonal stripes of that colour run across it.
fn fill_rounded(
    pixels: &mut Pixels,
    r: Rect,
    scale: f32,
    radius: f32,
    colour: [u8; 3],
    stripe: Option<[u8; 3]>,
) {
    let x0 = ((r.x * scale).round().max(0.0) as u32).min(pixels.width);
    let x1 = (((r.x + r.w) * scale).round().max(0.0) as u32).min(pixels.width);
    let y0 = ((r.y * scale).round().max(0.0) as u32).min(pixels.height);
    let y1 = (((r.y + r.h) * scale).round().max(0.0) as u32).min(pixels.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let radius = radius
        .min((x1 - x0) as f32 / 2.0)
        .min((y1 - y0) as f32 / 2.0);
    let pixel = [colour[0], colour[1], colour[2], 255];
    let stripe = stripe.map(|s| [s[0], s[1], s[2], 255]);
    let period = ((STRIPE * scale).round() as u32).max(3);
    let thick = scale.round().max(1.0) as u32;
    let stride = pixels.width as usize * 4;
    for y in y0..y1 {
        // Distance into the corner rows, from the top or the bottom edge.
        let from_edge = ((y - y0).min(y1 - 1 - y)) as f32 + 0.5;
        let indent = if from_edge < radius {
            let d = radius - from_edge;
            (radius - (radius * radius - d * d).max(0.0).sqrt()).round() as u32
        } else {
            0
        };
        let (a, b) = (x0 + indent, x1.saturating_sub(indent));
        if a >= b {
            continue;
        }
        let row = y as usize * stride;
        let (chunks, _) =
            pixels.rgba[row + a as usize * 4..row + b as usize * 4].as_chunks_mut::<4>();
        match stripe {
            None => {
                for chunk in chunks {
                    *chunk = pixel;
                }
            }
            Some(stripe) => {
                for (x, chunk) in (a..b).zip(chunks) {
                    *chunk = if (x + y) % period < thick {
                        stripe
                    } else {
                        pixel
                    };
                }
            }
        }
    }
}

/// Contrast ratio of two colours (WCAG 2), 1 to 21.
#[cfg(test)]
fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    fn luminance(c: [u8; 3]) -> f32 {
        let lin = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
    }
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;

    use diskmate_scan::{FileKind, Usage};

    use super::*;

    fn usage(bytes: u64) -> Usage {
        Usage {
            files: u64::from(bytes > 0),
            logical: bytes,
            allocated: bytes,
        }
    }

    /// R with folders a (60 in b, 20 own), c (15), d (1) and 4 own bytes.
    fn sample() -> DirTree {
        let nodes: Vec<(usize, OsString, Usage)> = vec![
            (0, "a".into(), usage(20)),
            (1, "b".into(), usage(60)),
            (0, "c".into(), usage(15)),
            (0, "d".into(), usage(1)),
        ];
        DirTree::from_nodes(Path::new("R"), usage(4), nodes).unwrap()
    }

    fn plain<'a>(classes: &'a [u32]) -> Colours<'a> {
        Colours {
            classes,
            kinds: &[],
        }
    }

    fn area_of(rects: &[Rect]) -> f32 {
        rects.iter().map(Rect::area).sum()
    }

    #[test]
    fn squarify_fills_the_area_in_proportion() {
        let sizes = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0];
        let area = Rect::new(10.0, 20.0, 600.0, 400.0);
        let rects = squarify(&sizes, area);
        assert_eq!(rects.len(), sizes.len());
        assert!((area_of(&rects) - area.area()).abs() < 1.0);
        let total: f64 = sizes.iter().sum();
        for (size, rect) in sizes.iter().zip(&rects) {
            let expected = (size / total) as f32 * area.area();
            assert!((rect.area() - expected).abs() < 1.0, "{rect:?} {expected}");
            assert!(rect.x >= area.x - 0.01 && rect.y >= area.y - 0.01);
            assert!(rect.x + rect.w <= area.x + area.w + 0.01);
            assert!(rect.y + rect.h <= area.y + area.h + 0.01);
        }
        // The classic example: no block is thinner than 1 : 3.
        for rect in &rects {
            let ratio = rect.w.max(rect.h) / rect.w.min(rect.h);
            assert!(ratio < 3.0, "{rect:?}");
        }
    }

    #[test]
    fn squarify_handles_nothing_to_lay_out() {
        assert!(squarify(&[], Rect::new(0.0, 0.0, 10.0, 10.0)).is_empty());
        let rects = squarify(&[1.0, 2.0], Rect::new(0.0, 0.0, 0.0, 10.0));
        assert!(rects.iter().all(|r| r.area() == 0.0));
    }

    #[test]
    fn lays_out_folders_files_and_nesting() {
        let tree = sample();
        let classes = vec![NO_CLASS; tree.len()];
        let p = Params {
            min_area: 0.0,
            ..Params::default()
        };
        let blocks = layout(
            &tree,
            tree.root(),
            &plain(&classes),
            None,
            Rect::new(0.0, 0.0, 1000.0, 1000.0),
            &p,
        );
        let top: Vec<&Block> = blocks.iter().filter(|b| b.depth == 1).collect();
        // a, c, the root's files, d; largest first.
        assert_eq!(top.len(), 4);
        assert_eq!(top[0].size, 80);
        assert!(matches!(top[2].kind, Kind::Files { count: 1, .. }));
        // a holds b and a's own files.
        let a = blocks.iter().position(|b| b.size == 80).unwrap();
        assert!(blocks[a].header && blocks[a].nested && !blocks[a].more);
        let inside: Vec<&Block> = blocks.iter().filter(|b| b.parent == Some(a)).collect();
        assert_eq!(inside.len(), 2);
        for b in inside {
            assert!(b.rect.x >= blocks[a].rect.x && b.rect.y >= blocks[a].rect.y + p.header);
            assert_eq!(
                top_level(&blocks, blocks.iter().position(|x| x == b).unwrap()),
                a
            );
        }
        // Areas follow sizes (gaps aside).
        let c = blocks.iter().find(|b| b.size == 15).unwrap();
        let ratio = blocks[a].rect.area() / c.rect.area();
        assert!((ratio - 80.0 / 15.0).abs() < 0.5, "{ratio}");
    }

    #[test]
    fn stops_at_the_levels_asked_for() {
        let tree = sample();
        let classes = vec![NO_CLASS; tree.len()];
        let area = Rect::new(0.0, 0.0, 1000.0, 1000.0);
        let p = Params {
            min_area: 0.0,
            depth: 1,
            ..Params::default()
        };
        let blocks = layout(&tree, tree.root(), &plain(&classes), None, area, &p);
        assert!(blocks
            .iter()
            .all(|b| b.depth == 1 && !b.nested && !b.header));
        // a has more inside: textured; c only has files: also; the
        // root's files are not a folder.
        let a = blocks.iter().find(|b| b.size == 80).unwrap();
        assert!(a.more && a.label);
        assert!(blocks
            .iter()
            .filter(|b| matches!(b.kind, Kind::Files { .. }))
            .all(|b| !b.more));
        let p = Params { depth: 2, ..p };
        let blocks = layout(&tree, tree.root(), &plain(&classes), None, area, &p);
        assert_eq!(blocks.iter().map(|b| b.depth).max(), Some(2));
        // b, inside a, is at the last level and has files inside.
        let b = blocks.iter().position(|b| b.size == 60).unwrap();
        assert!(blocks[b].more && !blocks[b].nested);
        assert_eq!(
            path_to(&blocks, b),
            vec![tree.node(tree.root()).children[0], {
                let a = tree.node(tree.root()).children[0];
                tree.node(a).children[0]
            }]
        );
    }

    #[test]
    fn a_folder_that_is_almost_all_one_folder_uses_no_level() {
        // R/u/alex/{x, y}: u holds alex and a few bytes of its own.
        let nodes: Vec<(usize, OsString, Usage)> = vec![
            (0, "u".into(), usage(2)),
            (1, "alex".into(), usage(0)),
            (2, "x".into(), usage(50)),
            (2, "y".into(), usage(30)),
            (0, "w".into(), usage(40)),
        ];
        let tree = DirTree::from_nodes(Path::new("R"), usage(0), nodes).unwrap();
        let classes = vec![NO_CLASS; tree.len()];
        let p = Params {
            min_area: 0.0,
            depth: 2,
            ..Params::default()
        };
        let area = Rect::new(0.0, 0.0, 1000.0, 1000.0);
        let blocks = layout(&tree, tree.root(), &plain(&classes), None, area, &p);
        // u (level 1), alex (still level 1), x and y (level 2).
        let x = blocks.iter().find(|b| b.size == 50).expect("x is drawn");
        assert_eq!(x.depth, 3);
        assert!(
            blocks
                .iter()
                .find(|b| b.size == 80 && b.depth == 2)
                .unwrap()
                .nested
        );
        // With alex at less than 90 %, u uses a level.
        let nodes: Vec<(usize, OsString, Usage)> = vec![
            (0, "u".into(), usage(20)),
            (1, "alex".into(), usage(0)),
            (2, "x".into(), usage(50)),
            (2, "y".into(), usage(30)),
            (0, "w".into(), usage(40)),
        ];
        let tree = DirTree::from_nodes(Path::new("R"), usage(0), nodes).unwrap();
        let blocks = layout(&tree, tree.root(), &plain(&classes), None, area, &p);
        let alex = blocks.iter().find(|b| b.size == 80).unwrap();
        assert!(alex.more && !alex.nested);
    }

    #[test]
    fn merges_blocks_that_are_too_small() {
        let tree = sample();
        let classes = vec![NO_CLASS; tree.len()];
        // 100 bytes on 10 000 px²: 1 byte is 100 px². Files (4) and d (1)
        // are below 500 px²; together they become one block.
        let p = Params {
            min_area: 500.0,
            ..Params::default()
        };
        let blocks = layout(
            &tree,
            tree.root(),
            &plain(&classes),
            None,
            Rect::new(0.0, 0.0, 100.0, 100.0),
            &p,
        );
        let top: Vec<&Block> = blocks.iter().filter(|b| b.depth == 1).collect();
        assert_eq!(top.len(), 3);
        let other = top
            .iter()
            .find(|b| matches!(b.kind, Kind::Other { count: 2, .. }))
            .expect("merged block");
        assert_eq!(other.size, 5);
    }

    #[test]
    fn stops_at_the_block_limit() {
        let tree = sample();
        let classes = vec![NO_CLASS; tree.len()];
        let p = Params {
            min_area: 0.0,
            max_blocks: 2,
            ..Params::default()
        };
        let blocks = layout(
            &tree,
            tree.root(),
            &plain(&classes),
            None,
            Rect::new(0.0, 0.0, 500.0, 500.0),
            &p,
        );
        assert_eq!(blocks.len(), 2);
    }

    #[test]
    fn files_of_the_focus_get_their_own_blocks() {
        let tree = sample();
        let a = tree.node(tree.root()).children[0];
        let classes = vec![NO_CLASS, 7, 7, NO_CLASS, NO_CLASS];
        let files = vec![
            FocusFile {
                name: "big.iso".into(),
                size: 15,
                area: 15,
                class: NO_CLASS,
                file_kind: FileKind::Archive as u8,
                modified_ms: None,
            },
            FocusFile {
                name: "small.txt".into(),
                size: 5,
                area: 5,
                class: 3,
                file_kind: FileKind::Document as u8,
                modified_ms: None,
            },
        ];
        let p = Params {
            min_area: 0.0,
            ..Params::default()
        };
        let blocks = layout(
            &tree,
            a,
            &plain(&classes),
            Some(&files),
            Rect::new(0.0, 0.0, 400.0, 400.0),
            &p,
        );
        let file = |i: usize| {
            blocks
                .iter()
                .find(|b| matches!(b.kind, Kind::File { file, .. } if file == i))
                .unwrap()
        };
        // A file takes the folder's class unless a rule matched it.
        assert_eq!(file(0).class, 7);
        assert!(!file(0).rule_start);
        assert_eq!(file(1).class, 3);
        assert!(file(1).rule_start);
        assert_eq!(file(0).file_kind, FileKind::Archive as u8);
        // The focus's files are listed one by one; folders inside keep one
        // block for theirs.
        assert!(blocks
            .iter()
            .all(|b| !matches!(b.kind, Kind::Files { dir, .. } if dir == a)));
    }

    #[test]
    fn hits_the_deepest_block() {
        let tree = sample();
        let classes = vec![NO_CLASS; tree.len()];
        let p = Params {
            min_area: 0.0,
            depth: 3,
            ..Params::default()
        };
        let blocks = layout(
            &tree,
            tree.root(),
            &plain(&classes),
            None,
            Rect::new(0.0, 0.0, 1000.0, 1000.0),
            &p,
        );
        let b = blocks.iter().position(|b| b.size == 60).unwrap();
        let r = blocks[b].rect;
        // In the middle of b lies b's block of files, inside b.
        let found = hit(&blocks, r.x + r.w / 2.0, r.y + r.h / 2.0).unwrap();
        assert_eq!(blocks[found].parent, Some(b));
        assert!(matches!(blocks[found].kind, Kind::Files { .. }));
        // In b's name strip, b itself.
        assert_eq!(hit(&blocks, r.x + 4.0, r.y + 4.0), Some(b));
        assert_eq!(blocks[top_level(&blocks, found)].size, 80);
        assert_eq!(hit(&blocks, -5.0, -5.0), None);
        assert!(blocks[top_level(&blocks, found)].enterable(&tree));
        // b has no subfolders but files of its own: entering lists them.
        assert!(blocks[b].enterable(&tree));
        let files = blocks
            .iter()
            .position(|b| matches!(b.kind, Kind::Files { .. }))
            .unwrap();
        assert!(!blocks[files].enterable(&tree));
        // The path to the files block is the folders around it.
        assert_eq!(path_to(&blocks, found).len(), 2);
    }

    #[test]
    fn classes_pass_down_to_subfolders() {
        let tree = sample();
        // a is node 1 (b, node 2, inside it); c node 3, d node 4.
        let classes = classify(&tree, &[(1, 0), (3, 2), (3, 4)]);
        assert_eq!(classes, vec![NO_CLASS, 0, 0, 2, NO_CLASS]);
        // Only where a rule starts is marked.
        let p = Params {
            min_area: 0.0,
            ..Params::default()
        };
        let colours = plain(&classes);
        let area = Rect::new(0.0, 0.0, 1000.0, 1000.0);
        let blocks = layout(&tree, tree.root(), &colours, None, area, &p);
        let a = blocks.iter().find(|b| b.size == 80).unwrap();
        let b = blocks.iter().find(|b| b.size == 60).unwrap();
        let c = blocks.iter().find(|b| b.size == 15).unwrap();
        assert!(a.rule_start && !b.rule_start && c.rule_start);
        // Inside a, a covers everything: no marks.
        let a = tree.node(tree.root()).children[0];
        let blocks = layout(&tree, a, &colours, None, area, &p);
        assert!(blocks.iter().all(|b| !b.rule_start));
    }

    #[test]
    fn blocks_take_the_kind_with_the_most_space() {
        let mut tree = sample();
        let ids: Vec<NodeId> = tree.ids().collect();
        let set = |tree: &mut DirTree, i: usize, kind: FileKind, bytes: u64| {
            let mut k = KindSizes::default();
            k.add(kind, bytes);
            tree.set_kinds(ids[i], k);
        };
        set(&mut tree, 1, FileKind::Image, 20 << 10); // a's own files
        set(&mut tree, 2, FileKind::Video, 60 << 10); // b
        set(&mut tree, 3, FileKind::Document, 15 << 10); // c
        let kinds = dominant_kinds(&tree);
        assert_eq!(kinds[0], FileKind::Video as u8);
        assert_eq!(kinds[1], FileKind::Video as u8, "a: 60 video, 20 images");
        assert_eq!(kinds[4], NO_KIND, "d has no kinds");
        let a = subtree_kinds(&tree, ids[1]);
        assert_eq!(a.bytes(FileKind::Image), 20 << 10);
        assert_eq!(a.bytes(FileKind::Video), 60 << 10);
        let classes = vec![NO_CLASS; tree.len()];
        let colours = Colours {
            classes: &classes,
            kinds: &kinds,
        };
        let p = Params {
            min_area: 0.0,
            ..Params::default()
        };
        let blocks = layout(
            &tree,
            tree.root(),
            &colours,
            None,
            Rect::new(0.0, 0.0, 1000.0, 1000.0),
            &p,
        );
        let a_files = blocks
            .iter()
            .find(|b| matches!(b.kind, Kind::Files { dir, .. } if dir == ids[1]))
            .unwrap();
        assert_eq!(a_files.file_kind, FileKind::Image as u8);
        assert!(dominant_kinds(&sample()).is_empty());
    }

    #[test]
    fn long_names_keep_both_ends() {
        assert_eq!(fit_middle("Users", 100.0, 4).as_deref(), Some("Users"));
        let fitted = fit_middle("npm-cache-content-v2-sha512", 100.0, 4).unwrap();
        assert!(
            fitted.starts_with("npm-") && fitted.ends_with('2'),
            "{fitted}"
        );
        assert!(fitted.contains('…'));
        assert!(text_width(&fitted) <= 100.0);
        // Too little room for a readable part.
        assert_eq!(fit_middle("npm-cache-content", 20.0, 4), None);
        let zh = fit_middle("微信文件和聊天记录的备份文件夹", 80.0, 3).unwrap();
        assert!(zh.starts_with('微') && zh.ends_with('夹'), "{zh}");
    }

    #[test]
    fn renders_blocks_over_the_card() {
        let block = Block {
            rect: Rect::new(1.0, 1.0, 8.0, 8.0),
            depth: 2,
            parent: None,
            kind: Kind::Files {
                dir: sample().root(),
                count: 1,
            },
            size: 1,
            class: 0,
            rule_start: false,
            file_kind: FileKind::Audio as u8,
            header: false,
            label: false,
            nested: false,
            more: false,
        };
        let palette = Palette::new(true);
        let image = render(std::slice::from_ref(&block), 20, 20, 2.0, &palette);
        assert_eq!(image.rgba.len(), 20 * 20 * 4);
        let at = |image: &Pixels, x: usize, y: usize| {
            image.rgba[(y * 20 + x) * 4..(y * 20 + x) * 4 + 3].to_vec()
        };
        assert_eq!(at(&image, 0, 0), palette.card);
        let fill = palette.fill(FileKind::Audio as u8, 2);
        assert_eq!(at(&image, 10, 10), fill);
        // Outside the block (x 2..18) on the right.
        assert_eq!(at(&image, 19, 10), palette.card);
        // Where a rule starts: an outline and a corner mark.
        let marked = Block {
            rule_start: true,
            ..block.clone()
        };
        let image = render(&[marked], 20, 20, 2.0, &palette);
        assert_eq!(at(&image, 2, 10), palette.cleanable);
        assert_eq!(at(&image, 16, 3), palette.cleanable);
        assert_eq!(at(&image, 10, 10), fill);
        // More inside: stripes.
        let more = Block {
            more: true,
            ..block
        };
        let image = render(&[more], 20, 20, 2.0, &palette);
        let stripe = palette.stripe(fill);
        let row: Vec<Vec<u8>> = (3..17).map(|x| at(&image, x, 10)).collect();
        assert!(row.contains(&stripe.to_vec()) && row.contains(&fill.to_vec()));
    }

    #[test]
    fn deeper_blocks_are_stronger() {
        for dark in [true, false] {
            let palette = Palette::new(dark);
            let distance = |c: [u8; 3]| {
                c.iter()
                    .zip(palette.card)
                    .map(|(a, b)| (i32::from(*a) - i32::from(b)).abs())
                    .sum::<i32>()
            };
            assert!(distance(palette.fill(0, 3)) > distance(palette.fill(0, 1)));
            assert!(distance(palette.fill(0, 1)) > distance(palette.fill(NO_KIND, 1)));
        }
    }

    /// Names and sizes are drawn in `Theme.text` on every fill, plain or
    /// striped, at every level: they must stay readable (WCAG AA, 4.5 : 1).
    #[test]
    fn text_stays_readable_on_every_fill() {
        for dark in [true, false] {
            let palette = Palette::new(dark);
            // `Theme.text`.
            let text = if dark {
                [0xF5, 0xF7, 0xFA]
            } else {
                [0x14, 0x17, 0x1C]
            };
            let kinds = (0..KIND_COUNT as u8).chain([NO_KIND]);
            for kind in kinds {
                for depth in 1..=MAX_DEPTH {
                    let fill = palette.fill(kind, depth);
                    for colour in [fill, palette.stripe(fill)] {
                        let ratio = contrast(text, colour);
                        assert!(
                            ratio >= 4.5,
                            "dark {dark}, kind {kind}, depth {depth}: {ratio:.2}"
                        );
                    }
                }
            }
        }
    }

    /// Neighbouring kinds stay apart at the first level.
    #[test]
    fn kinds_can_be_told_apart() {
        for dark in [true, false] {
            let palette = Palette::new(dark);
            for a in 0..KIND_COUNT as u8 {
                for b in a + 1..KIND_COUNT as u8 {
                    let (fa, fb) = (palette.fill(a, 2), palette.fill(b, 2));
                    let d: i32 = fa
                        .iter()
                        .zip(fb)
                        .map(|(x, y)| (i32::from(*x) - i32::from(y)).abs())
                        .sum();
                    assert!(d >= 12, "dark {dark}: kinds {a} and {b} too close ({d})");
                }
            }
        }
    }
}

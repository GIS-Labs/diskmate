//! The space map: a squarified treemap of a drive's directory tree,
//! drawn into a pixel buffer (docs/design/README.md, "空间分布").
//!
//! Only what is visible is laid out: the children of the folder in focus,
//! then their children and so on, breadth first, until blocks get smaller
//! than [`Params::min_area`] (merged into one "other" block per folder) or
//! [`Params::max_blocks`] is reached. A drive with hundreds of thousands of
//! folders therefore costs about as much as a few thousand blocks.
//!
//! The blocks are drawn into one image, so the window composes a single
//! picture. Hovering only moves an outline on top of it; the image is
//! drawn again only when the focus, the size or the theme changes.
//!
//! Nothing here touches the UI or the file system, so it is tested on its
//! own.

use std::collections::VecDeque;

use diskmate_scan::{DirTree, NodeId};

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

/// What a block stands for.
#[derive(Debug, Clone, PartialEq)]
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
    /// Its name is drawn in a strip along the top, above its children.
    pub header: bool,
    /// Big enough for its name.
    pub label: bool,
    /// Folders inside it are laid out.
    pub nested: bool,
}

impl Block {
    /// Whether clicking it can show what is inside.
    pub fn enterable(&self, tree: &DirTree) -> bool {
        match self.kind {
            Kind::Dir(id) => {
                let node = tree.node(id);
                !node.children.is_empty() || node.own.files > 0
            }
            _ => false,
        }
    }
}

/// Sizes of the map, in logical pixels.
#[derive(Debug, Clone, Copy)]
pub struct Params {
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
    /// A block needs this size for its name.
    pub label_min_w: f32,
    pub label_min_h: f32,
    /// A folder needs this size for its children to be drawn.
    pub nest_min: f32,
    /// At most this many blocks.
    pub max_blocks: usize,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            min_area: 160.0,
            gap_top: 2.0,
            gap: 1.0,
            pad: 3.0,
            header: 22.0,
            header_min_w: 72.0,
            header_min_h: 48.0,
            label_min_w: 56.0,
            label_min_h: 30.0,
            nest_min: 24.0,
            max_blocks: 40_000,
        }
    }
}

/// An item to lay out inside a folder.
struct Item {
    kind: Kind,
    size: u64,
    class: u32,
}

/// The items inside folder `dir`: its subfolders and its own files (one
/// block, or one per file for the folder in focus), largest first, empty
/// ones left out, those smaller than `min_size` merged into one.
fn items(
    tree: &DirTree,
    dir: NodeId,
    classes: &[u32],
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
            class: classes.get(child.index()).copied().unwrap_or(NO_CLASS),
        })
        .collect();
    match files {
        Some(files) => items.extend(files.iter().enumerate().map(|(i, f)| Item {
            kind: Kind::File { dir, file: i },
            size: f.area,
            class: if f.class == NO_CLASS { class } else { f.class },
        })),
        None => items.push(Item {
            kind: Kind::Files {
                dir,
                count: node.own.files,
            },
            size: node.own.allocated,
            class,
        }),
    }
    items.retain(|i| i.size > 0);
    items.sort_by_key(|i| std::cmp::Reverse(i.size));
    let small = items.partition_point(|i| i.size as f64 >= min_size);
    if items.len() - small > 1 {
        let rest = items.split_off(small);
        items.push(Item {
            kind: Kind::Other {
                dir,
                count: rest.len(),
            },
            size: rest.iter().map(|i| i.size).sum(),
            // Coloured like the folder, so that it does not look like a
            // hole in a coloured one.
            class,
        });
        // The merged block may be larger than the smallest shown one.
        items.sort_by_key(|i| std::cmp::Reverse(i.size));
    }
    items
}

/// Lays out the inside of folder `focus` in `area`. `classes` holds the
/// rule class of every node (see [`classify`]); `files` lists the focus
/// folder's own files when they should get a block each.
pub fn layout(
    tree: &DirTree,
    focus: NodeId,
    classes: &[u32],
    files: Option<&[FocusFile]>,
    area: Rect,
    p: &Params,
) -> Vec<Block> {
    let mut blocks = Vec::new();
    // Folders waiting for their children: (folder, area, depth of the
    // children, enclosing block, class).
    let mut queue = VecDeque::new();
    let class = classes.get(focus.index()).copied().unwrap_or(NO_CLASS);
    queue.push_back((focus, area, 1u16, None, class, files));
    while let Some((dir, area, depth, parent, class, files)) = queue.pop_front() {
        let total = tree.node(dir).total.allocated;
        if total == 0 || area.area() <= 0.0 {
            continue;
        }
        // Bytes per square pixel, from the folder's real size, so that the
        // sizes of the blocks stay comparable across folders.
        let min_size = p.min_area as f64 * total as f64 / area.area() as f64;
        let items = items(tree, dir, classes, class, files, min_size);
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
        for (item, rect) in items.into_iter().zip(squarify(&sizes, fill)) {
            if blocks.len() >= p.max_blocks {
                return blocks;
            }
            let rect = rect.inset(gap / 2.0, gap / 2.0, gap / 2.0, gap / 2.0);
            if rect.w < 1.0 || rect.h < 1.0 {
                continue;
            }
            let is_dir = matches!(item.kind, Kind::Dir(_));
            let header = is_dir && rect.w >= p.header_min_w && rect.h >= p.header_min_h;
            let nested = is_dir && rect.w >= p.nest_min && rect.h >= p.nest_min;
            // Without a name strip, the children of a folder start right
            // at its top, where its name would go.
            let label = rect.w >= p.label_min_w && (header || (!nested && rect.h >= p.label_min_h));
            let index = blocks.len();
            if let (true, Kind::Dir(child)) = (nested, &item.kind) {
                let top = if header { p.header } else { p.pad };
                let inner = rect.inset(p.pad, top, p.pad, p.pad);
                queue.push_back((*child, inner, depth + 1, Some(index), item.class, None));
            }
            blocks.push(Block {
                rect,
                depth,
                parent,
                kind: item.kind,
                size: item.size,
                class: item.class,
                header,
                label,
                nested,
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
pub fn top_level(blocks: &[Block], mut i: usize) -> usize {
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

/// Colours of the map for one theme: the card behind it, and the category
/// colours of theme.slint (`Theme.category`).
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub card: [u8; 3],
    pub neutral: [u8; 3],
    pub categories: [[u8; 3]; 5],
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        if dark {
            Palette {
                dark,
                card: [0x1E, 0x20, 0x26],
                neutral: [0x7A, 0x80, 0x8C],
                categories: [
                    [0x5A, 0xB8, 0xFF],
                    [0x2E, 0xE6, 0xD6],
                    [0xC2, 0x9B, 0xFF],
                    [0xFF, 0x9F, 0x5A],
                    [0x9B, 0xE1, 0x5D],
                ],
            }
        } else {
            Palette {
                dark,
                card: [0xFF, 0xFF, 0xFF],
                neutral: [0x8A, 0x90, 0x9B],
                categories: [
                    [0x0F, 0x6C, 0xBD],
                    [0x03, 0x83, 0x87],
                    [0x87, 0x64, 0xB8],
                    [0xCA, 0x50, 0x10],
                    [0x49, 0x82, 0x05],
                ],
            }
        }
    }

    /// Fill of a block: its category colour (or the neutral one) mixed
    /// into the card colour, a little stronger at each level so that the
    /// nesting stays readable.
    pub fn fill(&self, category: Option<usize>, depth: u16) -> [u8; 3] {
        let k = f32::from(depth.clamp(1, 4) - 1);
        let (colour, percent) = match category.and_then(|c| self.categories.get(c)) {
            Some(c) if self.dark => (*c, 24.0 + 9.0 * k),
            Some(c) => (*c, 16.0 + 7.0 * k),
            None if self.dark => (self.neutral, 10.0 + 4.0 * k),
            None => (self.neutral, 9.0 + 4.0 * k),
        };
        mix(self.card, colour, percent / 100.0)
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

/// Draws `blocks` at `scale` physical pixels per logical pixel into an
/// image of `width` by `height` physical pixels. `category` gives the
/// category of a rule class.
pub fn render(
    blocks: &[Block],
    width: u32,
    height: u32,
    scale: f32,
    palette: &Palette,
    category: impl Fn(u32) -> Option<usize>,
) -> Pixels {
    let mut pixels = Pixels {
        width,
        height,
        rgba: [palette.card[0], palette.card[1], palette.card[2], 255]
            .repeat(width as usize * height as usize),
    };
    for block in blocks {
        let class = block.class;
        let colour = palette.fill(
            (class != NO_CLASS).then(|| category(class)).flatten(),
            block.depth,
        );
        let r = block.rect;
        let radius = if block.depth == 1 {
            6.0
        } else if r.w > 16.0 && r.h > 16.0 {
            3.0
        } else {
            1.0
        };
        fill_rounded(&mut pixels, r, scale, radius * scale, colour);
    }
    pixels
}

/// Fills a rectangle (logical pixels) with rounded corners.
fn fill_rounded(pixels: &mut Pixels, r: Rect, scale: f32, radius: f32, colour: [u8; 3]) {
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
        for chunk in chunks {
            *chunk = pixel;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;

    use diskmate_scan::Usage;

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
            &classes,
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
        assert!(blocks[a].header && blocks[a].nested);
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
            &classes,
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
            &classes,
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
            },
            FocusFile {
                name: "small.txt".into(),
                size: 5,
                area: 5,
                class: 3,
            },
        ];
        let p = Params {
            min_area: 0.0,
            ..Params::default()
        };
        let blocks = layout(
            &tree,
            a,
            &classes,
            Some(&files),
            Rect::new(0.0, 0.0, 400.0, 400.0),
            &p,
        );
        let file_class = |i: usize| {
            blocks
                .iter()
                .find(|b| matches!(b.kind, Kind::File { file, .. } if file == i))
                .map(|b| b.class)
        };
        // A file takes the folder's class unless a rule matched it.
        assert_eq!(file_class(0), Some(7));
        assert_eq!(file_class(1), Some(3));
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
            ..Params::default()
        };
        let blocks = layout(
            &tree,
            tree.root(),
            &classes,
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
    }

    #[test]
    fn classes_pass_down_to_subfolders() {
        let tree = sample();
        // a is node 1 (b, node 2, inside it); c node 3, d node 4.
        let classes = classify(&tree, &[(1, 0), (3, 2), (3, 4)]);
        assert_eq!(classes, vec![NO_CLASS, 0, 0, 2, NO_CLASS]);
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
            header: false,
            label: false,
            nested: false,
        };
        let palette = Palette::new(true);
        let image = render(&[block], 20, 20, 2.0, &palette, |_| Some(2));
        assert_eq!(image.rgba.len(), 20 * 20 * 4);
        let at = |x: usize, y: usize| &image.rgba[(y * 20 + x) * 4..(y * 20 + x) * 4 + 3];
        assert_eq!(at(0, 0), palette.card);
        assert_eq!(at(10, 10), palette.fill(Some(2), 2));
        // Outside the block (x 2..18) on the right.
        assert_eq!(at(19, 10), palette.card);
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
            assert!(distance(palette.fill(Some(0), 3)) > distance(palette.fill(Some(0), 1)));
            assert!(distance(palette.fill(Some(0), 1)) > distance(palette.fill(None, 1)));
        }
    }
}

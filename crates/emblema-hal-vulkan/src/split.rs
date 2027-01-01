//! Copies into a part of an image, in pieces where the driver gets one wrong
//! ([`Workaround::SplitCopiesOntoTiles`]).
//!
//! Mesa's V3DV draws such a copy as a pass. Of one that is made of whole tiles
//! it does not load what the tiles held, which is right for the tiles alone.
//! In an image of over 256 tiles, though, the hardware draws several as one,
//! and those beside the copy are stored with nothing loaded. And it rounds the
//! size of a copy from one compressed image to another up to powers of two,
//! in blocks, and writes that much; of the image it has the whole blocks only.
//!
//! [`Workaround::SplitCopiesOntoTiles`]: emblema_hal::workarounds::Workaround::SplitCopiesOntoTiles

use emblema_hal::{Error, Result};

/// The most tiles an image has before the hardware draws several as one.
const TILES_ALONE: u64 = 256;

/// A rectangle of a copy, in texels from the copy's first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Piece {
    pub at: [u32; 2],
    pub size: [u32; 2],
}

/// A copy of `size` texels to `at` of a level of an image, and what the
/// driver makes of the image.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Landing {
    pub at: [u32; 2],
    pub size: [u32; 2],
    /// The level's size, and the first level's.
    pub level: [u32; 2],
    pub base: [u32; 2],
    pub mip: u32,
    /// Texels along a side of a compressed format's block, else one.
    pub block: u32,
    /// Bytes of a block, or of a texel.
    pub bytes: u32,
    /// Where in an image it comes from, if not from a buffer.
    pub from: Option<[u32; 2]>,
}

impl Landing {
    /// The copy as the driver gets it right, in pieces to be recorded one by
    /// one: a copy of several regions is drawn over the whole image.
    ///
    /// Pieces from a buffer are whole rows, or parts of a single one, so that
    /// the bytes of each are together: the driver goes wrong on the length of
    /// a buffer's rows where the format is compressed.
    ///
    /// The fewest there can be between two compressed images are still one for
    /// each power of two in the sides: about a hundred at most.
    ///
    /// Refused is what can't be had so: a copy that is one texel or block, on
    /// a tile, and the last of an image of many tiles; and one between
    /// compressed images that takes in a block the image's edge cuts short.
    pub fn split(&self) -> Result<Vec<Piece>> {
        // All of a level is drawn without regard to what it held. A compressed
        // one is copied block by block, not drawn, if it comes from the first.
        if self.size == self.level && (!self.rounds() || self.from == Some([0, 0])) {
            return Ok(vec![self.whole()]);
        }
        if self.rounds() && self.size.iter().any(|side| side % self.block != 0) {
            return Err(Error::Unsupported(
                "copying a block cut short by a texture's edge from one compressed texture to \
                 another, which this driver leaves out: copy the whole level, from the source's \
                 first block",
            ));
        }
        let size = self.size.map(|side| side.div_ceil(self.block));
        let whole = [(0, size[0])];
        let pieces = if self.rounds() {
            let [across, down] = [0, 1].map(|axis| powers(size[axis]));
            if self.right(&across, &down) {
                self.pieces(&across, &down)
            } else if let Some(down) = self.powers_off_tiles(1, 0, size[1]) {
                self.pieces(&across, &down)
            } else if let Some(across) = self.powers_off_tiles(0, 0, size[0]) {
                self.pieces(&across, &down)
            } else {
                return Err(REFUSED);
            }
        } else if self.right(&whole, &[(0, size[1])]) {
            vec![self.whole()]
        } else if let Some(down) = self.two_off_tiles(1, size[1]) {
            self.pieces(&whole, &down)
        } else if let Some(across) = self.two_off_tiles(0, size[0]) {
            self.pieces(&across, &[(0, size[1])])
        } else {
            return Err(REFUSED);
        };
        Ok(pieces)
    }

    /// All of it at once.
    pub fn whole(&self) -> Piece {
        Piece {
            at: [0, 0],
            size: self.size,
        }
    }

    /// Whether the driver rounds the copy's size up to powers of two.
    fn rounds(&self) -> bool {
        self.from.is_some() && self.block > 1
    }

    /// The tile of the pass the driver draws the copy by, in blocks, or a part
    /// of one: what fills whole tiles fills whole parts as well. For 16 bytes
    /// it is the Raspberry Pi 4's, and half the Pi 5's.
    fn tile(&self) -> [u32; 2] {
        match self.bytes {
            // From an image the pass is in the image's own format, and sRGB
            // and ten-bit ones take eight bytes a texel in it.
            0..=4 if self.from.is_none() => [64, 64],
            0..=8 => [64, 32],
            _ => [32, 32],
        }
    }

    /// Whether a part of the copy, `from` blocks into it along `axis`, fills
    /// the tiles it is on along that axis.
    fn fills(&self, axis: usize, from: u32, side: u32) -> bool {
        let tile = self.tile()[axis];
        // The image as the driver has it, in blocks, which may be one short
        // of the level where the image does not end on a block.
        let edge = ((self.base[axis] / self.block) >> self.mip).max(1);
        let at = self.at[axis] / self.block + from;
        at % tile == 0 && (side % tile == 0 || at + side >= edge)
    }

    /// Whether the driver gets every one of the pieces between these cuts
    /// right.
    fn right(&self, across: &[(u32, u32)], down: &[(u32, u32)]) -> bool {
        let fill = |axis, cuts: &[(u32, u32)]| {
            cuts.iter()
                .any(|(from, side)| self.fills(axis, *from, *side))
        };
        let [x, y] = [0, 1].map(|axis| {
            let blocks = self.level[axis].div_ceil(self.block);
            u64::from(blocks.div_ceil(self.tile()[axis]))
        });
        // None lies before the image's first tile, and the pass is no larger
        // than from there to the copy's end.
        let first = self.at == [0, 0] && across.len() == 1 && down.len() == 1;
        x * y <= TILES_ALONE || first || !fill(0, across) || !fill(1, down)
    }

    /// `side` in two along `axis`, neither filling its tiles, the first as
    /// long as can be.
    fn two_off_tiles(&self, axis: usize, side: u32) -> Option<[(u32, u32); 2]> {
        (1..side)
            .rev()
            .map(|first| [(0, first), (first, side - first)])
            .find(|cuts| {
                cuts.iter()
                    .all(|(from, side)| !self.fills(axis, *from, *side))
            })
    }

    /// `side` from `from` on along `axis` in powers of two, none filling its
    /// tiles, each as long as can be.
    fn powers_off_tiles(&self, axis: usize, from: u32, side: u32) -> Option<Vec<(u32, u32)>> {
        let largest = side.checked_ilog2()?;
        (0..=largest).rev().map(|bit| 1 << bit).find_map(|first| {
            if self.fills(axis, from, first) {
                return None;
            }
            let mut cuts = vec![(from, first)];
            if first < side {
                cuts.extend(self.powers_off_tiles(axis, from + first, side - first)?);
            }
            Some(cuts)
        })
    }

    /// The pieces between the cuts, which are in blocks, in texels. The last
    /// ends where the copy does, which may be within a block.
    fn pieces(&self, across: &[(u32, u32)], down: &[(u32, u32)]) -> Vec<Piece> {
        let texels = |axis: usize, (from, side): (u32, u32)| {
            let from = from * self.block;
            (from, (side * self.block).min(self.size[axis] - from))
        };
        down.iter()
            .flat_map(|down| {
                let (y, height) = texels(1, *down);
                across.iter().map(move |across| {
                    let (x, width) = texels(0, *across);
                    Piece {
                        at: [x, y],
                        size: [width, height],
                    }
                })
            })
            .collect()
    }
}

const REFUSED: Error = Error::Unsupported(
    "copying a single texel or block to the last corner of a texture, which this driver gets \
     wrong there: copy more of it",
);

/// `side` as powers of two, the largest first: where each begins, and it.
fn powers(side: u32) -> Vec<(u32, u32)> {
    let mut from = 0;
    (0..u32::BITS)
        .rev()
        .map(|bit| 1 << bit)
        .filter(|power| side & power != 0)
        .map(|power| {
            let cut = (from, power);
            from += power;
            cut
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many blocks beside `piece` the driver wipes or writes: what its
    /// source and the hardware do, without a word of the code above.
    fn harm(copy: &Landing, piece: &Piece) -> u64 {
        let tiles: &[_] = match copy.bytes {
            1..=4 if copy.from.is_none() => &[(64, 64)],
            // As it is, and sRGB or of ten bits.
            1..=4 => &[(64, 64), (64, 32)],
            8 => &[(64, 32)],
            // The Pi 4's and the Pi 5's.
            _ => &[(32, 32), (64, 32)],
        };
        let each = tiles.iter().map(|tile| harm_with(copy, piece, *tile));
        each.max().unwrap_or_default()
    }

    fn harm_with(copy: &Landing, piece: &Piece, (tile_x, tile_y): (u32, u32)) -> u64 {
        let image = copy.base.map(|side| match copy.from {
            Some(_) => side / copy.block,
            None => side.div_ceil(copy.block),
        });
        let (width, height) = ((image[0] >> copy.mip).max(1), (image[1] >> copy.mip).max(1));
        let x = (copy.at[0] + piece.at[0]) / copy.block;
        let y = (copy.at[1] + piece.at[1]) / copy.block;
        let (mut across, mut down) = (
            piece.size[0].div_ceil(copy.block),
            piece.size[1].div_ceil(copy.block),
        );
        let asked = u64::from(across) * u64::from(down);
        if copy.from.is_some() && copy.block > 1 {
            across = across.next_power_of_two();
            down = down.next_power_of_two();
        }
        let drawn = u64::from(across) * u64::from(down);
        let whole_tiles = x % tile_x == 0
            && y % tile_y == 0
            && (across % tile_x == 0 || x + across >= width)
            && (down % tile_y == 0 || y + down >= height);
        if !whole_tiles {
            return drawn - asked;
        }
        // The pass is as large as the copy reaches, and its supertiles grow
        // until there are 256 at most.
        let (right, bottom) = ((x + across).div_ceil(tile_x), (y + down).div_ceil(tile_y));
        let (mut w, mut h) = (1, 1);
        while right.div_ceil(w) * bottom.div_ceil(h) > 256 {
            if w < h {
                w += 1;
            } else {
                h += 1;
            }
        }
        let first = [x / tile_x / w * w, y / tile_y / h * h];
        let last = [
            right.div_ceil(w).saturating_mul(w).min(right),
            bottom.div_ceil(h).saturating_mul(h).min(bottom),
        ];
        let tiles = u64::from(last[0] - first[0]) * u64::from(last[1] - first[1]);
        let own = u64::from(right - x / tile_x) * u64::from(bottom - y / tile_y);
        (drawn - asked) + (tiles - own) * u64::from(tile_x * tile_y)
    }

    /// Every copy comes out whole, in pieces the driver does no harm with,
    /// and from a buffer in pieces whose bytes are together.
    #[test]
    fn the_pieces_make_up_the_copy_and_do_no_harm() {
        let (mut harmful, mut split, mut refused, mut all) = (0, 0, 0, 0);
        for (block, bytes) in [(1, 1), (1, 4), (1, 8), (1, 16), (4, 8), (4, 16), (8, 16)] {
            for from in [None, Some([0, 0]), Some([block, 0])] {
                for (base, mip) in [
                    ([2048, 2048], 0),
                    ([1985, 1089], 0),
                    ([1920, 1080], 0),
                    ([1091, 1091], 1),
                    ([128, 129], 0),
                ] {
                    for end in [0, block - 1] {
                        let base: [u32; 2] = base.map(|side| side * block + end);
                        let level = base.map(|side| side >> mip);
                        for at in [
                            [0, 0],
                            [0, 64],
                            [1888, 1056],
                            [1856, 832],
                            [1984, 1088],
                            [544, 544],
                            [7, 8],
                            [128, 128],
                        ] {
                            for size in [1, 2, 28, 32, 61, 64, 65, 96, 128, 300, 5000] {
                                for height in [size, 32, 1, 192] {
                                    let at = at.map(|at: u32| at * block);
                                    let size = [size, height];
                                    let size = [0, 1].map(|axis| {
                                        let left = level[axis].saturating_sub(at[axis]);
                                        (size[axis] * block).min(left)
                                    });
                                    if size.contains(&0) {
                                        continue;
                                    }
                                    let copy = Landing {
                                        at,
                                        size,
                                        level,
                                        base,
                                        mip,
                                        block,
                                        bytes,
                                        from,
                                    };
                                    all += 1;
                                    harmful += u32::from(harm(&copy, &copy.whole()) > 0);
                                    match check(&copy) {
                                        Some(pieces) => split += u32::from(pieces > 1),
                                        None => refused += 1,
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        println!("{all} copies, {harmful} go wrong whole, {split} split, {refused} refused");
        assert!(harmful > 100, "{harmful}");
        // Hardly any for nothing.
        assert!(
            split + refused < harmful * 3,
            "{split} split, {refused} refused"
        );
    }

    /// The pieces it comes in, or nothing where it is refused.
    fn check(copy: &Landing) -> Option<usize> {
        let Ok(pieces) = copy.split() else {
            let few = copy.size.iter().all(|side| side.div_ceil(copy.block) <= 2);
            let short = copy.size.iter().any(|side| side % copy.block != 0);
            assert!(few || short && copy.from.is_some(), "{copy:?}");
            return None;
        };
        let area = |size: [u32; 2]| u64::from(size[0]) * u64::from(size[1]);
        let sum: u64 = pieces.iter().map(|piece| area(piece.size)).sum();
        assert_eq!(sum, area(copy.size), "{copy:?}: {pieces:?}");
        for (i, piece) in pieces.iter().enumerate() {
            assert!(!piece.size.contains(&0), "{copy:?}: {pieces:?}");
            let end = [0, 1].map(|axis| piece.at[axis] + piece.size[axis]);
            for axis in [0, 1] {
                assert!(piece.at[axis] % copy.block == 0, "{copy:?}: {pieces:?}");
                let to_the_end = end[axis] == copy.size[axis];
                assert!(
                    to_the_end || end[axis] < copy.size[axis] && end[axis] % copy.block == 0,
                    "{copy:?}: {pieces:?}"
                );
            }
            // Of one area, and none over another: all of it.
            for other in &pieces[..i] {
                let apart = (0..2).any(|axis| {
                    end[axis] <= other.at[axis]
                        || other.at[axis] + other.size[axis] <= piece.at[axis]
                });
                assert!(apart, "{copy:?}: {pieces:?}");
            }
            let exact = copy.size == copy.level && copy.from != Some([copy.block, 0]);
            if !exact {
                assert_eq!(harm(copy, piece), 0, "{copy:?}: {piece:?}");
            }
            let together = piece.size[0] == copy.size[0] || copy.size[1] <= copy.block;
            assert!(copy.from.is_some() || together, "{copy:?}: {pieces:?}");
        }
        Some(pieces.len())
    }

    #[test]
    fn only_a_copy_that_would_go_wrong_is_split() {
        let split = |at, size, level| {
            let copy = Landing {
                at,
                size,
                level,
                base: level,
                mip: 0,
                block: 1,
                bytes: 4,
                from: None,
            };
            copy.split().map(|pieces| pieces.len()).ok()
        };
        let large = [2048, 2048];
        assert_eq!(split([0, 0], large, large), Some(1), "all of it");
        assert_eq!(split([1856, 1856], [64, 64], large), Some(2));
        assert_eq!(split([1856, 1856], [63, 64], large), Some(1));
        assert_eq!(split([1855, 1856], [64, 64], large), Some(1));
        assert_eq!(split([1824, 1856], [64, 64], large), Some(1), "half a tile");
        assert_eq!(split([128, 128], [1, 1], [129, 129]), Some(1), "few tiles");
        assert_eq!(split([0, 0], [64, 64], large), Some(1), "the first tile");
        assert_eq!(split([1984, 1984], [1, 1], [1985, 1985]), None);
    }

    /// The driver has no such block, and would leave it out without a word.
    #[test]
    fn a_block_the_edge_cuts_short_is_refused_between_compressed_images() {
        let copy = Landing {
            at: [0, 0],
            size: [64, 90],
            level: [128, 90],
            base: [128, 90],
            mip: 0,
            block: 4,
            bytes: 16,
            from: Some([0, 0]),
        };
        assert!(copy.split().is_err());
        let fits = Landing {
            size: [64, 88],
            ..copy
        };
        assert!(fits.split().is_ok());
        let buffer = Landing { from: None, ..copy };
        assert!(buffer.split().is_ok());
        let whole = Landing {
            size: copy.level,
            ..copy
        };
        assert_eq!(whole.split().map(|pieces| pieces.len()).ok(), Some(1));
    }
}

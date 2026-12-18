//! The B-tree page sizes the loader's index builds keep to: nbtree.h's, for
//! 8 KiB pages.

use crate::exchange::maxalign;

/// `BTMaxItemSize`: the most an entry may take, a third of a page's room
/// less a heap TID's (2,704 bytes), `MAXALIGN_DOWN((BLCKSZ -
/// MAXALIGN(SizeOfPageHeaderData + 3 * sizeof(ItemIdData)) -
/// MAXALIGN(sizeof(BTPageOpaqueData))) / 3) - MAXALIGN(sizeof(ItemPointerData))`.
pub const MAX_ITEM_SIZE: usize =
    (8192 - maxalign(24 + 3 * 4) - maxalign(16)) / 3 / 8 * 8 - maxalign(6);

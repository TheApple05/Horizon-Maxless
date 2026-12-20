//! Map files keep their vanilla block position. In a moving Overworld the
//! extra height identifies the same physical marker after a frame changes.
use horizon_client::maxless::{
    self, BigInt,
    compact::{INLINE_BYTES, Prefix},
};
use horizon_core::nbt::Tag;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::game) enum MarkerHeight {
    Inline(BigInt),
    Interval(Prefix),
}

impl MarkerHeight {
    /// Make the fallback position independent of the writer's origin. Heights
    /// outside the vanilla integer range are distinguished by the extra field.
    pub(super) fn bind(pos: &mut [i32; 3], origin: Option<&BigInt>) -> Option<Self> {
        let y = origin? + pos[1];
        pos[1] = i32::try_from(&y).unwrap_or(0);
        Some(match Prefix::for_block(&y) {
            Some(prefix) => Self::Interval(prefix),
            None => Self::Inline(y),
        })
    }

    pub(super) fn project(&self, origin: &BigInt) -> Option<i32> {
        let y = match self {
            Self::Inline(y) => i32::try_from(y - origin).ok()?,
            Self::Interval(prefix) => prefix.project(origin)?,
        };
        maxless::covers(f64::from(y)).then_some(y)
    }

    pub(super) fn tag(&self) -> Tag {
        match self {
            Self::Inline(y) => Tag::ByteArray(y.to_signed_bytes_be()),
            Self::Interval(p) => Tag::String(p.to_string().as_str().into()),
        }
    }

    /// An absent field is a native or legacy position. A malformed field
    /// cannot safely be treated as an unanchored marker.
    pub(super) fn read(record: &Tag) -> Option<Option<Self>> {
        match record.get("horizon_maxless_y") {
            None => Some(None),
            Some(Tag::ByteArray(bytes)) if !bytes.is_empty() && bytes.len() <= INLINE_BYTES => {
                Some(Some(Self::Inline(BigInt::from_signed_bytes_be(bytes))))
            }
            Some(Tag::String(s)) => {
                let token = s.to_string_lossy();
                if token.contains('.') {
                    return None;
                }
                Some(Some(Self::Interval(Prefix::parse(&token)?.0)))
            }
            _ => None,
        }
    }
}

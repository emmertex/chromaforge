//! Why a photo's image file was not read or written, in the words the results use (`why`, `error`). A frontend
//! translates them, so each is a sentence of its own here and listed in [`ALL`]; what the system or a parser says is
//! passed on as it is, after one of the [`LEADS`] where there is more to say.

macro_rules! reasons {
    ($($(#[$doc:meta])* $name:ident = $text:expr;)*) => {
        $($(#[$doc])* pub const $name: &str = $text;)*
        /// Every one of them.
        pub const ALL: &[&str] = &[$($name),*];
    };
}

reasons! {
    MISSING = "the file is missing or offline";
    NO_HEADER = "its JPEG header can't be read";
    LINK = "it is a link or not a regular file";
    LINK_NOT_FOLLOWED = "it is a link or not a regular file, and links are not followed";
    HARD_LINK = "the file has another name on disk (a hard link), which a rewrite would part it from";
    READ_ONLY = "the file is read-only";
    NOT_PERMITTED = "you do not have permission to change the file";
    READ_ONLY_VOLUME = "the file is on a read-only volume";
    OTHER_OWNER = lcc_catalog::safe_file::OWNER_NOT_KEPT;
    TOO_LARGE = "the file is too large to be rewritten";
    EXTENDED_XMP = "its XMP continues in an extended packet, which is not supported";
    NEW_HEADER = "its new JPEG header would not be readable";
    NOT_READ_BACK = "the new file would not read back as the catalog has it";
    FILE_CHANGED = "the file changed while it was being read: try again";
    PHOTO_GONE = "the photo was moved or changed since this was planned";
    PHOTO_CHANGED = "the photo changed while its file was being read: read it again";
    /// Two records of one file: the job writes it for the first.
    SAME_FILE = "it is the same file as another photo, which is written";
    INTERNAL = "an internal error ended the work on its file";
    /// A sync leaves a photo both sides changed.
    CONFLICT = "both sides changed: say which one wins";
    /// A flush leaves a photo both sides changed.
    CONFLICT_WAITS = "both sides changed: read or write the photo to say which one wins";
    /// A sync leaves a photo without a baseline.
    NO_BASELINE = "there is no baseline to say which side is newer: read or write it";
    /// A flush leaves a change that waited: the photo had no baseline its file still agrees with.
    OTHERWISE = "the file says something else, and there is no baseline to say which side is newer: read or write the photo";
    PACKET_CUT_OFF = "its XMP packet is cut off or too large to be read whole";
    /// The parser's words follow.
    PACKET_UNREADABLE = "its XMP packet can't be read:";
    /// The names of the categories follow.
    ALSO_CHANGES = "writing it would also change what the file says of:";
    /// The error follows.
    NOT_RECORDED = "the file was written, but the catalog could not record it:";
    /// The rest of a job after one of those.
    CATALOG_UNSAVED = "not written: the catalog could not be saved";
    /// [`lcc_catalog::safe_file`] left the original.
    CHANGED_MEANWHILE = lcc_catalog::safe_file::CHANGED_MEANWHILE;
    READ_BACK_DIFFERENT = lcc_catalog::safe_file::READ_BACK_DIFFERENT;
    // [`lcc_meta::JpegXmpWriteError`], as it says so itself
    INVALID_JPEG = "invalid or truncated JPEG marker stream";
    AMBIGUOUS_XMP = "multiple or extended JPEG XMP packets require manual reconciliation";
    INVALID_XMP = "invalid or unmergeable XMP packet";
    PACKET_TOO_LARGE = "XMP packet exceeds the JPEG APP1 size limit";
    MULTI_PICTURE = "the JPEG holds more than one picture (a gain map, motion photo or MPO)";
    TRAILING_DATA = "data follows the JPEG image (a trailing preview, video or gain map)";
    SIGNED_CONTENT = "the JPEG carries signed content credentials that a rewrite would break";
}

/// The ones that more follows, after a space.
pub const LEADS: &[&str] = &[PACKET_UNREADABLE, ALSO_CHANGES, NOT_RECORDED];

#[cfg(test)]
mod tests {
    use super::*;

    /// What the packet writer says of a file it leaves is listed too, or a frontend would show it untranslated.
    #[test]
    fn the_words_of_the_packet_writer_are_listed() {
        use lcc_meta::JpegXmpWriteError as E;
        for e in [E::InvalidJpeg, E::AmbiguousXmp, E::InvalidXmp, E::PacketTooLarge, E::MultiPicture, E::TrailingData, E::SignedContent] {
            assert!(ALL.contains(&e.to_string().as_str()), "{e:?}: {e}");
        }
        assert!(LEADS.iter().all(|lead| ALL.contains(lead) && lead.ends_with(':')));
    }
}

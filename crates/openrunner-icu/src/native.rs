//! The ICU4C calls of the search, made as the .NET runtime's
//! `pal_collation.c` (release/8.0) makes them for the root culture and
//! `CompareOptions.None`: the root collator from `ucol_open("")`, a break
//! iterator from `BreakIteratorRuleNew` (lines 520-551), and one string search
//! that later searches reuse through `usearch_setText` and
//! `usearch_setPattern` (`GetSearchIteratorUsingCollator`, lines 750-852).
//!
//! The search object lives for the whole process behind a mutex, as .NET
//! keeps it in its sort handle cache. ICU starts at the first search that
//! leaves the ordinal shortcut.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;
use std::sync::Mutex;

use crate::Error;

type UErrorCode = c_int;

#[repr(C)]
struct UCollator {
    _opaque: [u8; 0],
}

#[repr(C)]
struct UBreakIterator {
    _opaque: [u8; 0],
}

#[repr(C)]
struct UStringSearch {
    _opaque: [u8; 0],
}

/// `USEARCH_DONE`: no match.
pub(crate) const DONE: i32 = -1;

// The archives keep ICU's default symbol renaming, so every name carries the
// major version and cannot bind to another ICU of the system.
unsafe extern "C" {
    #[link_name = "ucol_open_72"]
    fn ucol_open(locale: *const c_char, status: *mut UErrorCode) -> *mut UCollator;
    #[link_name = "ucol_close_72"]
    fn ucol_close(collator: *mut UCollator);
    #[link_name = "ubrk_openRules_72"]
    fn ubrk_open_rules(
        rules: *const u16,
        rules_length: i32,
        text: *const u16,
        text_length: i32,
        parse_error: *mut c_void,
        status: *mut UErrorCode,
    ) -> *mut UBreakIterator;
    #[link_name = "ubrk_close_72"]
    fn ubrk_close(breaker: *mut UBreakIterator);
    #[link_name = "usearch_openFromCollator_72"]
    fn usearch_open_from_collator(
        pattern: *const u16,
        pattern_length: i32,
        text: *const u16,
        text_length: i32,
        collator: *const UCollator,
        breaker: *mut UBreakIterator,
        status: *mut UErrorCode,
    ) -> *mut UStringSearch;
    #[link_name = "usearch_close_72"]
    fn usearch_close(search: *mut UStringSearch);
    #[link_name = "usearch_setText_72"]
    fn usearch_set_text(
        search: *mut UStringSearch,
        text: *const u16,
        text_length: i32,
        status: *mut UErrorCode,
    );
    #[link_name = "usearch_setPattern_72"]
    fn usearch_set_pattern(
        search: *mut UStringSearch,
        pattern: *const u16,
        pattern_length: i32,
        status: *mut UErrorCode,
    );
    #[link_name = "usearch_first_72"]
    fn usearch_first(search: *mut UStringSearch, status: *mut UErrorCode) -> i32;
    #[link_name = "usearch_last_72"]
    fn usearch_last(search: *mut UStringSearch, status: *mut UErrorCode) -> i32;
    #[link_name = "u_getVersion_72"]
    fn u_get_version(version: *mut u8);
}

/// `BreakIteratorRuleNew` of `pal_collation.c:520-551`, character for
/// character. .NET falls back to older rules when ICU refuses these; this
/// crate reports the refusal instead.
const BREAK_RULES: &str = concat!(
    "!!quoted_literals_only; \n",
    "$CR          = [\\p{Grapheme_Cluster_Break = CR}]; \n",
    "$LF          = [\\p{Grapheme_Cluster_Break = LF}]; \n",
    "$Control     = [[\\p{Grapheme_Cluster_Break = Control}]]; \n",
    "$Extend      = [[\\p{Grapheme_Cluster_Break = Extend}]]; \n",
    "$ZWJ         = [\\p{Grapheme_Cluster_Break = ZWJ}]; \n",
    "$Regional_Indicator = [\\p{Grapheme_Cluster_Break = Regional_Indicator}]; \n",
    "$Prepend     = [\\p{Grapheme_Cluster_Break = Prepend}]; \n",
    "$SpacingMark = [\\p{Grapheme_Cluster_Break = SpacingMark}]; \n",
    "$Virama      = [\\p{Gujr}\\p{sc=Telu}\\p{sc=Mlym}\\p{sc=Orya}\\p{sc=Beng}\\p{sc=Deva}&\\p{Indic_Syllabic_Category=Virama}]; \n",
    "$LinkingConsonant = [\\p{Gujr}\\p{sc=Telu}\\p{sc=Mlym}\\p{sc=Orya}\\p{sc=Beng}\\p{sc=Deva}&\\p{Indic_Syllabic_Category=Consonant}]; \n",
    "$ExtCccZwj   = [[\\p{gcb=Extend}-\\p{ccc=0}] \\p{gcb=ZWJ}]; \n",
    "$L           = [\\p{Grapheme_Cluster_Break = L}]; \n",
    "$V           = [\\p{Grapheme_Cluster_Break = V}]; \n",
    "$T           = [\\p{Grapheme_Cluster_Break = T}]; \n",
    "$LV          = [\\p{Grapheme_Cluster_Break = LV}]; \n",
    "$LVT         = [\\p{Grapheme_Cluster_Break = LVT}]; \n",
    "$Extended_Pict = [:ExtPict:]; \n",
    "!!chain; \n",
    "!!lookAheadHardBreak; \n",
    "$L ($L | $V | $LV | $LVT); \n",
    "($LV | $V) ($V | $T); \n",
    "($LVT | $T) $T; \n",
    "[^$Control $CR $LF] ($Extend | $ZWJ); \n",
    "[^$Control $CR $LF] $SpacingMark; \n",
    "$Prepend [^$Control $CR $LF]; \n",
    "$LinkingConsonant $ExtCccZwj* $Virama $ExtCccZwj* $LinkingConsonant; \n",
    "$Extended_Pict $Extend* $ZWJ $Extended_Pict; \n",
    "^$Prepend* $Regional_Indicator $Regional_Indicator / $Regional_Indicator; \n",
    "^$Prepend* $Regional_Indicator $Regional_Indicator; \n",
    ".;",
);

/// The first text of the break iterator, until the search sets its own.
static EMPTY: [u16; 1] = [0];

/// The ICU objects of the search. Null members are not open yet.
struct IcuSearch {
    collator: *mut UCollator,
    breaker: *mut UBreakIterator,
    search: *mut UStringSearch,
}

// SAFETY: the objects are only used while `SEARCH` is locked, so one thread
// at a time uses them; ICU objects that are not shared between threads may
// move between threads.
unsafe impl Send for IcuSearch {}

static SEARCH: Mutex<Option<IcuSearch>> = Mutex::new(None);

/// Finds `target` in `source` with ICU and returns the UTF-16 index, or
/// `DONE`. `source` is not empty; the ordinal shortcut answers an empty one.
pub(crate) fn find(source: &[u16], target: &[u16], first: bool) -> Result<i32, Error> {
    let source_length = icu_length(source.len())?;
    let target_length = icu_length(target.len())?;
    let mut guard = SEARCH.lock().map_err(|_| Error::Poisoned)?;
    let search = match guard.as_mut() {
        Some(search) => {
            search.reuse(source, source_length, target, target_length)?;
            search
        }
        None => guard.insert(IcuSearch::open(
            source,
            source_length,
            target,
            target_length,
        )?),
    };
    if first { search.first() } else { search.last() }
}

/// ICU counts UTF-16 units in `int32_t`.
pub(crate) fn icu_length(length: usize) -> Result<i32, Error> {
    i32::try_from(length).map_err(|_| Error::TooLong)
}

/// The ICU release linked into the program: major and minor version.
pub(crate) fn version() -> (u8, u8) {
    let mut version = [0_u8; 4];
    // SAFETY: `u_getVersion` writes `U_MAX_VERSION_LENGTH` (4) bytes.
    unsafe { u_get_version(version.as_mut_ptr()) };
    (version[0], version[1])
}

fn check(status: UErrorCode) -> Result<(), Error> {
    // `U_FAILURE`: codes above zero are errors, codes below are warnings.
    if status > 0 {
        Err(Error::Icu(status))
    } else {
        Ok(())
    }
}

impl IcuSearch {
    fn open(
        source: &[u16],
        source_length: i32,
        target: &[u16],
        target_length: i32,
    ) -> Result<IcuSearch, Error> {
        let mut status = 0;
        let mut opened = IcuSearch {
            collator: ptr::null_mut(),
            breaker: ptr::null_mut(),
            search: ptr::null_mut(),
        };
        // SAFETY: the locale is a NUL-terminated string and `status` is valid.
        opened.collator = unsafe { ucol_open(c"".as_ptr(), &raw mut status) };
        check(status)?;
        let rules: Vec<u16> = BREAK_RULES.encode_utf16().collect();
        let rules_length = icu_length(rules.len())?;
        // SAFETY: the rules live through the call with their length, the
        // empty text is static because the break iterator keeps its pointer
        // (.NET passes a static `emptyString` too), and ICU accepts a null
        // parse error.
        opened.breaker = unsafe {
            ubrk_open_rules(
                rules.as_ptr(),
                rules_length,
                EMPTY.as_ptr(),
                0,
                ptr::null_mut(),
                &raw mut status,
            )
        };
        check(status)?;
        // SAFETY: the pattern and the text live through the call with their
        // lengths, and the collator and the break iterator are open. The
        // search keeps both pointers; `reuse` replaces them before each later
        // search, as .NET does with its cached search.
        opened.search = unsafe {
            usearch_open_from_collator(
                target.as_ptr(),
                target_length,
                source.as_ptr(),
                source_length,
                opened.collator,
                opened.breaker,
                &raw mut status,
            )
        };
        check(status)?;
        Ok(opened)
    }

    fn reuse(
        &mut self,
        source: &[u16],
        source_length: i32,
        target: &[u16],
        target_length: i32,
    ) -> Result<(), Error> {
        let mut status = 0;
        // The text and pattern of the last search are gone by now. Neither
        // call reads them: `usearch_setText` hands the new text to the
        // iterators, `usearch_setPattern` reads only the new pattern
        // (`i18n/usearch.cpp`).
        // SAFETY: the search is open and the text lives through the search.
        unsafe { usearch_set_text(self.search, source.as_ptr(), source_length, &raw mut status) };
        check(status)?;
        // SAFETY: the search is open and the pattern lives through the search.
        unsafe {
            usearch_set_pattern(self.search, target.as_ptr(), target_length, &raw mut status);
        }
        check(status)
    }

    fn first(&mut self) -> Result<i32, Error> {
        let mut status = 0;
        // SAFETY: the search is open with a live text and pattern.
        let index = unsafe { usearch_first(self.search, &raw mut status) };
        check(status)?;
        Ok(index)
    }

    /// `GlobalizationNative_LastIndexOf` (`pal_collation.c:995`) also turns
    /// a match of zero length near the end into the source length. Only a
    /// target that the collator ignores matches with zero length, and the
    /// root collator ignores none of the units `lib.rs` lets through
    /// (measured with `ucol_strcoll` against the empty string), so that step
    /// is not ported.
    fn last(&mut self) -> Result<i32, Error> {
        let mut status = 0;
        // SAFETY: the search is open with a live text and pattern.
        let index = unsafe { usearch_last(self.search, &raw mut status) };
        check(status)?;
        Ok(index)
    }
}

impl Drop for IcuSearch {
    /// Closes what `open` opened when a later step of `open` fails. The
    /// shared search is never dropped.
    fn drop(&mut self) {
        if !self.search.is_null() {
            // SAFETY: the search is open and closed once.
            unsafe { usearch_close(self.search) };
        }
        if !self.breaker.is_null() {
            // SAFETY: the search that used the break iterator is closed.
            unsafe { ubrk_close(self.breaker) };
        }
        if !self.collator.is_null() {
            // SAFETY: the search that used the collator is closed.
            unsafe { ucol_close(self.collator) };
        }
    }
}

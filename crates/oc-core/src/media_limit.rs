//! `MediaLimit` (`session/media-limit.ts`, 2.4.6 #68824): media bounds learned from provider rejections.
//! Process-global only, nothing durable (like `thinking_signature`): explicit per-request count caps are
//! shared per pre-hook route (provider/model/baseURL), while fallback halving, per-turn/per-message caps and
//! payload byte caps stay scoped to (session, route). Cleared per session when compaction shrinks its history.

use std::collections::HashMap;

use oc_ai::catalog::ResolvedModel;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Image,
    Pdf,
    Video,
    Audio,
}

pub const KINDS: [MediaKind; 4] = [
    MediaKind::Image,
    MediaKind::Pdf,
    MediaKind::Video,
    MediaKind::Audio,
];

impl MediaKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }
}

/// `MediaCounts`: sendable media parts per kind in one request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaCounts {
    pub image: usize,
    pub pdf: usize,
    pub video: usize,
    pub audio: usize,
}

impl MediaCounts {
    pub fn get(&self, kind: MediaKind) -> usize {
        match kind {
            MediaKind::Image => self.image,
            MediaKind::Pdf => self.pdf,
            MediaKind::Video => self.video,
            MediaKind::Audio => self.audio,
        }
    }

    pub fn increment(&mut self, kind: MediaKind) {
        match kind {
            MediaKind::Image => self.image += 1,
            MediaKind::Pdf => self.pdf += 1,
            MediaKind::Video => self.video += 1,
            MediaKind::Audio => self.audio += 1,
        }
    }
}

/// A learned cap: retry above `trigger`, trim down to `target`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub trigger: usize,
    pub target: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaWindows {
    pub image: Option<Window>,
    pub pdf: Option<Window>,
    pub video: Option<Window>,
    pub audio: Option<Window>,
}

impl MediaWindows {
    pub fn get(&self, kind: MediaKind) -> Option<Window> {
        match kind {
            MediaKind::Image => self.image,
            MediaKind::Pdf => self.pdf,
            MediaKind::Video => self.video,
            MediaKind::Audio => self.audio,
        }
    }

    pub fn set(&mut self, kind: MediaKind, window: Window) {
        match kind {
            MediaKind::Image => self.image = Some(window),
            MediaKind::Pdf => self.pdf = Some(window),
            MediaKind::Video => self.video = Some(window),
            MediaKind::Audio => self.audio = Some(window),
        }
    }

    fn any(&self) -> bool {
        self.image.is_some() || self.pdf.is_some() || self.video.is_some() || self.audio.is_some()
    }
}

/// `Bounds`: the learned caps applying to one (session, route) request, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    pub counts: MediaWindows,
    pub total_bytes: Option<Window>,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid regex")
}

static KIND_PATTERNS: Lazy<Vec<(MediaKind, Regex)>> = Lazy::new(|| {
    [
        (
            MediaKind::Pdf,
            r"(?i)\bpdfs?\b|\bdocuments?\b|\btoo_many_pdfs\b",
        ),
        (MediaKind::Video, r"(?i)\bvideos?\b|\btoo_many_videos\b"),
        (MediaKind::Audio, r"(?i)\baudios?\b|\btoo_many_audios\b"),
        (MediaKind::Image, r"(?i)\bimages?\b|\btoo_many_images\b"),
    ]
    .iter()
    .map(|(kind, pattern)| (*kind, re(pattern)))
    .collect()
});

static MAX_COUNT_PATTERNS: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)\bmax(?:imum)?(?:\s+allowed)?(?:\s+(?:number\s+of\s+)?(?:images?|pdfs?|documents?|videos?|audios?))?(?:\s+for\s+model\s+\S+)?(?:\s+(?:of|is))?(?:\s*:\s*|\s*\(\s*|\s+)(\d+)\b",
        r"(?i)\bat most (\d+) (?:new )?(?:image|pdf|document|video|audio)(?:s|\(s\))?\b",
        r"(?i)\b(?:\d+|images?|pdfs?|documents?|pages?|videos?|audios?)\s*>\s*(\d+)\b",
        r"(?i)\blimit\s*(?:of\s+|\(\s*)(\d+)\b",
        r"(?i)\bmay include (one|\d+) (?:images?|pdfs?|documents?|videos?|audios?)\b",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});

static SCOPED_CAP_PATTERN: Lazy<Regex> = Lazy::new(|| re(r"(?i)\bper (?:turn|message)\b"));

/// `parseMediaCountLimit`: which media kind(s) and optional numeric cap a provider media-limit error reported.
pub fn parse_media_count_limit(message: &str) -> (Vec<MediaKind>, Option<usize>) {
    let matched: Vec<MediaKind> = KIND_PATTERNS
        .iter()
        .filter(|(_, p)| p.is_match(message))
        .map(|(kind, _)| *kind)
        .collect();
    let kinds = if matched.is_empty() {
        KINDS.to_vec()
    } else {
        matched
    };
    let raw = MAX_COUNT_PATTERNS
        .iter()
        .filter_map(|p| p.captures(message))
        .find_map(|c| c.get(1).map(|m| m.as_str().to_string()));
    let max = raw.and_then(|value| {
        if value.eq_ignore_ascii_case("one") {
            Some(1)
        } else {
            value.parse::<usize>().ok()
        }
    });
    (kinds, max)
}

// Leaves ~25% headroom below a learned count cap so following turns keep the provider's prompt cache warm.
fn to_window(trigger: usize) -> Window {
    Window {
        trigger,
        target: if trigger <= 1 {
            trigger
        } else {
            ((trigger * 3) / 4).max(1)
        },
    }
}

fn merge_counts(
    route: Option<&MediaWindows>,
    session: Option<&MediaWindows>,
) -> Option<MediaWindows> {
    match (route, session) {
        (None, None) => None,
        (Some(route), None) => Some(*route),
        (None, Some(session)) => Some(*session),
        (Some(route), Some(session)) => {
            let mut merged = *route;
            for kind in KINDS {
                if let Some(sc) = session.get(kind)
                    && merged
                        .get(kind)
                        .is_none_or(|current| sc.trigger < current.trigger)
                {
                    merged.set(kind, sc);
                }
            }
            Some(merged)
        }
    }
}

enum NextCap {
    Reuse,
    Explicit(usize),
    Halved(usize),
}

fn next_cap(count: usize, max: Option<usize>, prev: usize) -> Option<NextCap> {
    // Another concurrent session may have already lowered the route cap below what this request sent.
    if prev < count && max.is_none_or(|max| max >= prev) {
        return Some(NextCap::Reuse);
    }
    if let Some(max) = max
        && max < count
        && max < prev
    {
        return Some(NextCap::Explicit(max));
    }
    let halved = if count <= 1 {
        if max == Some(0) && prev > 0 {
            Some(0)
        } else {
            None
        }
    } else {
        Some((count.min(prev) / 2).max(1))
    };
    match halved {
        Some(cap) if cap < prev => Some(NextCap::Halved(cap)),
        _ => None,
    }
}

// Explicit per-request count caps are shared per pre-hook route (provider/model/baseURL), matching
// ThinkingSignature. Fallback halving, per-turn/per-message caps, and payload byte caps stay scoped to
// (session, route) so model switches don't inherit another route's limit.
fn route_key(resolved: &ResolvedModel) -> String {
    let base_url = resolved
        .language_model
        .route
        .endpoint
        .base_url
        .as_deref()
        .unwrap_or("");
    format!(
        "{}/{}/{base_url}",
        resolved.model.provider_id, resolved.model.id
    )
}

#[derive(Default)]
struct State {
    route_counts: HashMap<String, MediaWindows>,
    sessions: HashMap<String, HashMap<String, Bounds>>,
}

static STATE: Lazy<Mutex<State>> = Lazy::new(|| Mutex::new(State::default()));

fn set_session(state: &mut State, session_id: &str, key: &str, patch: Bounds) {
    let by_route = state.sessions.entry(session_id.to_string()).or_default();
    let entry = by_route.entry(key.to_string()).or_insert(Bounds {
        counts: MediaWindows::default(),
        total_bytes: None,
    });
    // `setSession` spreads the patch over the existing bounds, so an untouched half survives.
    if patch.counts.any() {
        entry.counts = patch.counts;
    }
    if patch.total_bytes.is_some() {
        entry.total_bytes = patch.total_bytes;
    }
}

fn bounds_keyed(session_id: &str, key: &str) -> Option<Bounds> {
    let state = STATE.lock();
    let session = state
        .sessions
        .get(session_id)
        .and_then(|by_route| by_route.get(key))
        .copied();
    let session_counts = session.map(|bounds| bounds.counts);
    let counts = merge_counts(state.route_counts.get(key), session_counts.as_ref());
    if counts.is_none() && session.and_then(|s| s.total_bytes).is_none() {
        return None;
    }
    Some(Bounds {
        counts: counts.unwrap_or_default(),
        total_bytes: session.and_then(|s| s.total_bytes),
    })
}

fn record_count_failure_keyed(
    session_id: &str,
    key: &str,
    message: &str,
    sent: &MediaCounts,
) -> bool {
    let (kinds, max) = parse_media_count_limit(message);
    let share_across_route = max.is_some() && !SCOPED_CAP_PATTERN.is_match(message);
    let mut state = STATE.lock();
    let current_route = state.route_counts.get(key).copied();
    let current_session = state
        .sessions
        .get(session_id)
        .and_then(|by_route| by_route.get(key))
        .map(|bounds| bounds.counts);
    let mut next_route = current_route;
    let mut next_session = current_session;
    let mut will_shrink = false;

    for kind in kinds {
        let count = sent.get(kind);
        if count == 0 {
            continue;
        }
        let prev = current_route
            .and_then(|windows| windows.get(kind))
            .map(|window| window.trigger)
            .unwrap_or(usize::MAX)
            .min(
                current_session
                    .and_then(|windows| windows.get(kind))
                    .map(|window| window.trigger)
                    .unwrap_or(usize::MAX),
            );
        let Some(update) = next_cap(count, max, prev) else {
            continue;
        };
        will_shrink = true;
        match update {
            NextCap::Reuse => {}
            NextCap::Explicit(cap) if share_across_route => {
                let windows = next_route.get_or_insert_with(MediaWindows::default);
                windows.set(kind, to_window(cap));
            }
            NextCap::Explicit(cap) | NextCap::Halved(cap) => {
                let windows = next_session.get_or_insert_with(MediaWindows::default);
                windows.set(kind, to_window(cap));
            }
        }
    }

    if !will_shrink {
        return false;
    }
    if next_route != current_route
        && let Some(windows) = next_route
    {
        state.route_counts.insert(key.to_string(), windows);
    }
    if next_session != current_session
        && let Some(windows) = next_session
    {
        set_session(
            &mut state,
            session_id,
            key,
            Bounds {
                counts: windows,
                total_bytes: None,
            },
        );
    }
    true
}

fn record_payload_failure_keyed(session_id: &str, key: &str, sent_bytes: usize) -> bool {
    if sent_bytes == 0 {
        return false;
    }
    let mut state = STATE.lock();
    let prev = state
        .sessions
        .get(session_id)
        .and_then(|by_route| by_route.get(key))
        .and_then(|bounds| bounds.total_bytes)
        .map(|window| window.trigger);
    // Upstream computes signed `prev - 1`; a learned trigger of 0 makes the next one negative and stops.
    if prev == Some(0) {
        return false;
    }
    let trigger = prev.map_or(sent_bytes - 1, |prev| prev.min(sent_bytes) - 1);
    set_session(
        &mut state,
        session_id,
        key,
        Bounds {
            counts: MediaWindows::default(),
            total_bytes: Some(Window {
                trigger,
                target: trigger / 2,
            }),
        },
    );
    true
}

/// `bounds`: learned per-route and per-session media caps, or `None` when none apply.
pub fn bounds(session_id: &str, resolved: &ResolvedModel) -> Option<Bounds> {
    bounds_keyed(session_id, &route_key(resolved))
}

/// `recordCountFailure`: records a provider media-count rejection; returns true when the retry sends fewer items.
pub fn record_count_failure(
    session_id: &str,
    resolved: &ResolvedModel,
    message: &str,
    sent: &MediaCounts,
) -> bool {
    record_count_failure_keyed(session_id, &route_key(resolved), message, sent)
}

/// `recordPayloadFailure`: tightens the session's inline media byte budget for this route after a
/// payload-too-large rejection.
pub fn record_payload_failure(
    session_id: &str,
    resolved: &ResolvedModel,
    sent_bytes: usize,
) -> bool {
    record_payload_failure_keyed(session_id, &route_key(resolved), sent_bytes)
}

/// `clearSession`: clears a session's learned per-session media caps after compaction shrinks its history.
pub fn clear_session(session_id: &str) {
    STATE.lock().sessions.remove(session_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(image: usize) -> MediaCounts {
        MediaCounts {
            image,
            ..Default::default()
        }
    }

    // media-limit.test.ts "extracts media kind and numeric cap across provider wordings".
    #[test]
    fn parse_media_count_limits() {
        let cases: &[(&str, &[MediaKind], Option<usize>)] = &[
            (
                "Invalid data for image - reason too many images in request (max 32)",
                &[MediaKind::Image],
                Some(32),
            ),
            (
                "Too many images in request: 35 > 30",
                &[MediaKind::Image],
                Some(30),
            ),
            (
                "[invalid_request_error] request contains 52 images, exceeding the maximum of 50 allowed per request",
                &[MediaKind::Image],
                Some(50),
            ),
            (
                "Total number of images exceeds the maximum allowed of 20.",
                &[MediaKind::Image],
                Some(20),
            ),
            (
                "too many images: maximum allowed for model gemini-4-neon is 10, got 12",
                &[MediaKind::Image],
                Some(10),
            ),
            (
                "At most 8 image(s) may be provided in one prompt.",
                &[MediaKind::Image],
                Some(8),
            ),
            (
                "[invalid_parameter] Image count exceeds limit: 101 (max: 100)",
                &[MediaKind::Image],
                Some(100),
            ),
            (
                "Exceeded maximum number of images (50) allowed in the request.",
                &[MediaKind::Image],
                Some(50),
            ),
            (
                ".messages[24]: Too many images: max 600 images per request, got 601",
                &[MediaKind::Image],
                Some(600),
            ),
            (
                "The request failed because the number of the input image (54) exceeds the limit (50).",
                &[MediaKind::Image],
                Some(50),
            ),
            (
                "This turn adds 111 images; this model takes at most 4 new images per turn.",
                &[MediaKind::Image],
                Some(4),
            ),
            (
                "At most 8 images per request (MAX_IMAGES).",
                &[MediaKind::Image],
                Some(8),
            ),
            (
                "Too many PDFs in request: 6 > 3",
                &[MediaKind::Pdf],
                Some(3),
            ),
            (
                "[too_many_videos] A request may include one video, earlier messages included.",
                &[MediaKind::Video],
                Some(1),
            ),
            (
                "Too much media: 0 document pages + 102 images > 100",
                &[MediaKind::Pdf, MediaKind::Image],
                Some(100),
            ),
            (
                "too many images and documents: 104 + 1 > 100",
                &[MediaKind::Pdf, MediaKind::Image],
                Some(100),
            ),
            (
                "Too many images in request. Max is 10.",
                &[MediaKind::Image],
                Some(10),
            ),
            ("Too many images<h1>413</h1>", &[MediaKind::Image], None),
            (
                "Request contains too many images",
                &[MediaKind::Image],
                None,
            ),
            (
                "too much media",
                &[
                    MediaKind::Image,
                    MediaKind::Pdf,
                    MediaKind::Video,
                    MediaKind::Audio,
                ],
                None,
            ),
        ];
        for (message, kinds, max) in cases {
            assert_eq!(
                parse_media_count_limit(message),
                (kinds.to_vec(), *max),
                "{message}"
            );
        }
    }

    // media-limit.test.ts "shares explicit request caps across the route, while keeping unnumbered halving
    // and per-turn caps per session" (keyed at the route key the public wrappers compute).
    #[test]
    fn learned_bounds_scoping() {
        let route = "gateway/vision/https://gateway.test/v1";
        let other_route = "other/vision-2/https://other.test/v1";
        let (s1, s2) = ("ses_media_1", "ses_media_2");

        // Unnumbered rejection halves only for s1 and clears on compaction.
        assert!(record_count_failure_keyed(
            s1,
            route,
            "Request contains too many images",
            &counts(10)
        ));
        assert_eq!(
            bounds_keyed(s1, route).unwrap().counts.image,
            Some(Window {
                trigger: 5,
                target: 3
            })
        );
        assert_eq!(bounds_keyed(s2, route), None);

        // Explicit per-turn cap also stays scoped to s1.
        assert!(record_count_failure_keyed(
            s1,
            route,
            "this model takes at most 4 new images per turn",
            &counts(5)
        ));
        assert_eq!(
            bounds_keyed(s1, route).unwrap().counts.image,
            Some(Window {
                trigger: 4,
                target: 3
            })
        );
        assert_eq!(bounds_keyed(s2, route), None);

        clear_session(s1);
        assert_eq!(bounds_keyed(s1, route), None);

        // Explicit per-message cap stays scoped to (session, route) and does not leak across models.
        assert!(record_count_failure_keyed(
            s1,
            route,
            "at most 2 images per message",
            &counts(3)
        ));
        assert_eq!(
            bounds_keyed(s1, route).unwrap().counts.image,
            Some(Window {
                trigger: 2,
                target: 1
            })
        );
        assert_eq!(bounds_keyed(s1, other_route), None);
        clear_session(s1);

        // Explicit per-request cap is shared across both sessions on the route; an in-flight second session
        // that sent 33 images retries against 32 instead of double-halving to 16.
        assert!(record_count_failure_keyed(
            s1,
            route,
            "too many images in request (max 32)",
            &counts(33)
        ));
        assert!(record_count_failure_keyed(
            s2,
            route,
            "too many images in request (max 32)",
            &counts(33)
        ));
        assert_eq!(
            bounds_keyed(s2, route).unwrap().counts.image,
            Some(Window {
                trigger: 32,
                target: 24
            })
        );
        clear_session(s1);
        assert_eq!(
            bounds_keyed(s1, route).unwrap().counts.image,
            Some(Window {
                trigger: 32,
                target: 24
            })
        );
        clear_session(s2);

        // Session payload byte caps are also scoped per route so switching models clears them immediately.
        assert!(record_payload_failure_keyed(s1, route, 1000));
        assert_eq!(
            bounds_keyed(s1, route).unwrap().total_bytes,
            Some(Window {
                trigger: 999,
                target: 499
            })
        );
        assert_eq!(bounds_keyed(s1, other_route), None);
        clear_session(s1);
    }
}

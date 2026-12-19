use std::path::{Path, PathBuf};

use gpui::ImageId;

use crate::folder::{FolderNavigator, paths_equal};
use crate::model::TransformState;

/// Tracks GPU paint health of the currently active canvas texture (`active_render_id`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum PaintStatus {
    /// No image is currently bound to the canvas.
    #[default]
    None,
    /// `render_id` has been assigned to the canvas and is awaiting its first successful GPU paint.
    Pending(ImageId),
    /// `render_id` was successfully painted on the GPU at least once.
    Painted(ImageId),
    /// `render_id` failed GPU upload/drawing and the canvas is showing the error fallback page.
    Failed { image_id: ImageId, error: String },
}

/// Pure, UI-independent state machine separating the *requested* navigation path,
/// *actually displayed* image identity, and *GPU paint health*, preventing destructive,
/// file-bound, or transform operations from targeting an undisplayed, loading, or failed image.
#[derive(Debug, Default, Clone)]
pub struct DisplaySession {
    pub requested_path: Option<PathBuf>,
    pub displayed_path: Option<PathBuf>,
    /// The `base_render.id` of the currently displayed `LoadedImage`.
    pub displayed_base_image_id: Option<ImageId>,
    /// The `active_render.id` currently bound to the canvas (base or transformed render).
    pub active_render_id: Option<ImageId>,
    /// Authoritative GPU paint health for `active_render_id`.
    pub paint_status: PaintStatus,
    pub is_loading: bool,
    pub load_error: Option<String>,
    pub load_generation: u64,
}

impl DisplaySession {
    /// Starts loading `path`, bumping `load_generation` to invalidate any older in-flight task.
    /// `displayed_path`, `displayed_base_image_id`, `active_render_id`, and `paint_status` are
    /// intentionally kept paired with the previous visible image until the new image resolves
    /// (or fails) to avoid visual jolt, while `actionable_displayed_path` and transform entry
    /// immediately block all operations.
    pub fn begin_load(&mut self, path: PathBuf) -> u64 {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.requested_path = Some(path);
        self.is_loading = true;
        self.load_error = None;
        self.load_generation
    }

    /// Commits a successful load if and only if `generation` and `path` match the active request.
    /// The newly bound `base_image_id` starts in `PaintStatus::Pending` until first GPU paint succeeds.
    pub fn finish_load_ok(
        &mut self,
        generation: u64,
        path: PathBuf,
        base_image_id: ImageId,
    ) -> bool {
        if generation != self.load_generation {
            return false;
        }
        let Some(req) = self.requested_path.as_deref() else {
            return false;
        };
        if !paths_equal(req, &path) {
            return false;
        }
        self.is_loading = false;
        self.load_error = None;
        self.displayed_path = Some(path);
        self.displayed_base_image_id = Some(base_image_id);
        self.active_render_id = Some(base_image_id);
        self.paint_status = PaintStatus::Pending(base_image_id);
        true
    }

    /// Commits a failed load if `generation` matches the active request, clearing displayed state.
    pub fn finish_load_err(&mut self, generation: u64, err: String) -> bool {
        if generation != self.load_generation {
            return false;
        }
        self.is_loading = false;
        self.displayed_path = None;
        self.displayed_base_image_id = None;
        self.active_render_id = None;
        self.paint_status = PaintStatus::None;
        self.load_error = Some(err);
        true
    }

    /// Clears the view and bumps `load_generation` so no older background load can resurrect content.
    pub fn clear_view(&mut self) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.requested_path = None;
        self.displayed_path = None;
        self.displayed_base_image_id = None;
        self.active_render_id = None;
        self.paint_status = PaintStatus::None;
        self.is_loading = false;
        self.load_error = None;
    }

    /// Binds a new `active_render_id` (e.g., after applying or resetting a rotation/flip)
    /// and resets paint status to `Pending` unless already confirmed painted for this ID.
    pub fn set_active_render_id(&mut self, render_id: ImageId) {
        self.active_render_id = Some(render_id);
        if self.paint_status != PaintStatus::Painted(render_id) {
            self.paint_status = PaintStatus::Pending(render_id);
        }
    }

    /// Records a successful GPU paint for `image_id`.
    /// Ignores stale callbacks for non-active images and returns `true` only on state transition.
    pub fn mark_paint_succeeded(&mut self, image_id: ImageId) -> bool {
        if self.active_render_id != Some(image_id) {
            return false;
        }
        if self.paint_status == PaintStatus::Painted(image_id) {
            return false;
        }
        self.paint_status = PaintStatus::Painted(image_id);
        true
    }

    /// Records a GPU paint failure for `image_id`.
    /// Stale deferred failures from an already-replaced image are rejected so they can never
    /// obscure a healthy new image. Returns `true` only on state transition (deduplicated).
    pub fn mark_paint_failed(&mut self, image_id: ImageId, error: String) -> bool {
        if self.active_render_id != Some(image_id) {
            return false;
        }
        if matches!(&self.paint_status, PaintStatus::Failed { image_id: cur, .. } if *cur == image_id)
        {
            return false;
        }
        self.paint_status = PaintStatus::Failed { image_id, error };
        true
    }

    /// Returns the active GPU paint error message, if and only if it belongs to `active_render_id`.
    pub fn paint_error(&self) -> Option<&str> {
        match &self.paint_status {
            PaintStatus::Failed { image_id, error } if Some(*image_id) == self.active_render_id => {
                Some(error.as_str())
            }
            _ => None,
        }
    }

    /// Returns whether the currently bound `active_render_id` has succeeded GPU painting.
    pub fn is_paint_confirmed(&self) -> bool {
        matches!(self.paint_status, PaintStatus::Painted(id) if Some(id) == self.active_render_id)
    }

    /// Returns whether `image_id` is already confirmed painted as the current active render.
    pub fn is_paint_confirmed_for(&self, image_id: ImageId) -> bool {
        self.active_render_id == Some(image_id)
            && self.paint_status == PaintStatus::Painted(image_id)
    }

    /// Returns the path safe for file-bound operations (delete, copy image/path, reveal, wallpaper)
    /// ONLY when loading is complete, no load/paint error is active, the current GPU texture has
    /// confirmed at least one successful paint, and displayed / requested / navigator paths agree.
    pub fn actionable_displayed_path<'a>(
        &'a self,
        navigator_current: Option<&Path>,
    ) -> Option<&'a Path> {
        if self.is_loading || self.load_error.is_some() || !self.is_paint_confirmed() {
            return None;
        }
        let displayed = self.displayed_path.as_deref()?;
        let requested = self.requested_path.as_deref()?;
        let nav_cur = navigator_current?;
        if paths_equal(displayed, requested) && paths_equal(displayed, nav_cur) {
            Some(displayed)
        } else {
            None
        }
    }

    /// Unified delete validation for both keyboard (`Delete`) and toolbar button.
    pub fn validate_delete(
        &self,
        navigator_current: Option<&Path>,
        key_is_held: bool,
    ) -> Result<PathBuf, DeleteBlockReason> {
        if key_is_held {
            return Err(DeleteBlockReason::KeyHeldRepeat);
        }
        if self.is_loading {
            return Err(DeleteBlockReason::StillLoading);
        }
        if self.load_error.is_some() || self.displayed_path.is_none() {
            return Err(DeleteBlockReason::NoDisplayedImage);
        }
        if self.paint_error().is_some() {
            return Err(DeleteBlockReason::PaintFailed);
        }
        if !self.is_paint_confirmed() {
            return Err(DeleteBlockReason::PaintPending);
        }
        match self.actionable_displayed_path(navigator_current) {
            Some(path) => Ok(path.to_path_buf()),
            None => Err(DeleteBlockReason::PathMismatch),
        }
    }

    /// Executes a validated delete via `delete_fn`, updates `navigator` & session state,
    /// invalidates any prior load generation, and returns the next path to load (if any).
    pub fn delete_displayed<F>(
        &mut self,
        navigator: &mut FolderNavigator,
        key_is_held: bool,
        mut delete_fn: F,
    ) -> Result<DeleteOutcome, DeleteError>
    where
        F: FnMut(&Path) -> Result<(), String>,
    {
        let target = self
            .validate_delete(navigator.current().map(PathBuf::as_path), key_is_held)
            .map_err(DeleteError::Blocked)?;

        delete_fn(&target).map_err(DeleteError::TrashFailed)?;

        // Invalidate any stale in-flight tasks immediately and clear displayed state
        self.clear_view();

        let next_path = navigator.remove_path(&target);
        Ok(DeleteOutcome {
            deleted_path: target,
            next_path,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteBlockReason {
    KeyHeldRepeat,
    StillLoading,
    NoDisplayedImage,
    PaintFailed,
    PaintPending,
    PathMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteError {
    Blocked(DeleteBlockReason),
    TrashFailed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteOutcome {
    pub deleted_path: PathBuf,
    pub next_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransformRejectReason {
    Loading,
    ErrorActive,
    NoDisplayedImage,
    SourceImageMismatch,
    PathMismatch,
}

/// Ticket uniquely identifying one background transform build bound to BOTH a specific
/// load generation AND the exact source `base_render.id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransformTicket {
    pub image_generation: u64,
    pub source_image_id: ImageId,
    pub transform_version: u64,
    pub transform: TransformState,
}

/// Coordinates non-blocking background rotation/flip builds so UI stays responsive on large images
/// and multi-frame animations, while stale or mismatched-source results are rejected cleanly.
#[derive(Debug, Default, Clone)]
pub struct TransformTracker {
    pub desired: TransformState,
    pub applied: TransformState,
    pub transform_version: u64,
    pub is_transforming: bool,
}

impl TransformTracker {
    pub fn reset(&mut self) {
        self.transform_version = self.transform_version.wrapping_add(1);
        self.desired = TransformState::default();
        self.applied = TransformState::default();
        self.is_transforming = false;
    }

    /// Unified transform entry gate: refuses transforms while another image is loading, while a
    /// load/paint error is active, or when `source_image_id` / displayed / requested / navigator
    /// paths are not strictly in agreement. Does NOT mutate tracker state when rejected.
    pub fn request_checked(
        &mut self,
        session: &DisplaySession,
        navigator_current: Option<&Path>,
        source_image_id: ImageId,
        new_transform: TransformState,
    ) -> Result<Option<TransformTicket>, TransformRejectReason> {
        if session.is_loading {
            return Err(TransformRejectReason::Loading);
        }
        if session.load_error.is_some() || session.paint_error().is_some() {
            return Err(TransformRejectReason::ErrorActive);
        }
        let Some(displayed) = session.displayed_path.as_deref() else {
            return Err(TransformRejectReason::NoDisplayedImage);
        };
        if session.displayed_base_image_id != Some(source_image_id) {
            return Err(TransformRejectReason::SourceImageMismatch);
        }
        let Some(requested) = session.requested_path.as_deref() else {
            return Err(TransformRejectReason::PathMismatch);
        };
        let Some(nav_cur) = navigator_current else {
            return Err(TransformRejectReason::PathMismatch);
        };
        if !paths_equal(displayed, requested) || !paths_equal(displayed, nav_cur) {
            return Err(TransformRejectReason::PathMismatch);
        }

        self.transform_version = self.transform_version.wrapping_add(1);
        self.desired = new_transform;
        if new_transform.is_identity() {
            self.applied = TransformState::default();
            self.is_transforming = false;
            return Ok(None);
        }
        self.is_transforming = true;
        Ok(Some(TransformTicket {
            image_generation: session.load_generation,
            source_image_id,
            transform_version: self.transform_version,
            transform: new_transform,
        }))
    }

    /// Validates a completed background transform against ALL THREE of:
    /// 1. current `load_generation`
    /// 2. current `displayed_base_image_id`
    /// 3. latest `transform_version`
    /// Returns `true` only if the result matches the currently displayed source image.
    pub fn commit(
        &mut self,
        ticket: TransformTicket,
        current_image_generation: u64,
        current_base_image_id: Option<ImageId>,
    ) -> bool {
        if ticket.image_generation != current_image_generation
            || Some(ticket.source_image_id) != current_base_image_id
            || ticket.transform_version != self.transform_version
        {
            return false;
        }
        self.applied = ticket.transform;
        self.is_transforming = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Arc;

    use crate::image_engine::decode::swap_rb_in_place;
    use crate::image_engine::{build_transformed_render, extract_frame_rgba};
    use crate::model::Rotation;
    use gpui::RenderImage;
    use image::{Delay, Frame, Rgba, RgbaImage};
    use smallvec::SmallVec;

    fn make_solid_bgra_render(width: u32, height: u32, rgba: [u8; 4]) -> Arc<RenderImage> {
        let mut img = RgbaImage::from_pixel(width, height, Rgba(rgba));
        swap_rb_in_place(&mut img);
        let frames: SmallVec<[Frame; 1]> = smallvec::smallvec![Frame::from_parts(
            img,
            0,
            0,
            Delay::from_numer_denom_ms(0, 1)
        )];
        Arc::new(RenderImage::new(frames))
    }

    fn dummy_image_id(tag: u8) -> ImageId {
        make_solid_bgra_render(1, 1, [tag, tag, tag, 255]).id
    }

    /// Controllable delayed fake decoder queue: caller explicitly decides when each
    /// in-flight request resolves (and in what order, or with error).
    struct FakeDecoder {
        pending: VecDeque<(u64, PathBuf, Option<Arc<RenderImage>>)>,
    }

    impl FakeDecoder {
        fn new() -> Self {
            Self {
                pending: VecDeque::new(),
            }
        }

        fn enqueue(&mut self, gen_id: u64, path: PathBuf) {
            self.pending.push_back((gen_id, path, None));
        }

        fn resolve_by_gen(
            &mut self,
            session: &mut DisplaySession,
            gen_id: u64,
            result: Result<(), &str>,
        ) -> bool {
            self.resolve_and_paint(session, gen_id, result, true)
        }

        fn resolve_and_paint(
            &mut self,
            session: &mut DisplaySession,
            gen_id: u64,
            result: Result<(), &str>,
            confirm_first_paint: bool,
        ) -> bool {
            let pos = self
                .pending
                .iter()
                .position(|(g, _, _)| *g == gen_id)
                .expect("gen_id must exist in fake decoder");
            let (_, path, render_opt) = self.pending.remove(pos).unwrap();
            let image_id = render_opt
                .as_ref()
                .map(|r| r.id)
                .unwrap_or_else(|| dummy_image_id((gen_id & 0xFF) as u8));
            match result {
                Ok(()) => {
                    let ok = session.finish_load_ok(gen_id, path, image_id);
                    if ok && confirm_first_paint {
                        session.mark_paint_succeeded(image_id);
                    }
                    ok
                }
                Err(msg) => session.finish_load_err(gen_id, msg.to_string()),
            }
        }
    }

    struct FakeRecycleBin {
        deleted: Vec<PathBuf>,
    }

    impl FakeRecycleBin {
        fn new() -> Self {
            Self {
                deleted: Vec::new(),
            }
        }

        fn trash(&mut self, path: &Path) -> Result<(), String> {
            self.deleted.push(path.to_path_buf());
            Ok(())
        }
    }

    fn make_nav(names: &[&str]) -> FolderNavigator {
        let entries: Vec<PathBuf> = names
            .iter()
            .map(|n| PathBuf::from(format!(r"C:\Photos\{n}")))
            .collect();
        FolderNavigator {
            directory: Some(PathBuf::from(r"C:\Photos")),
            current_index: if entries.is_empty() { None } else { Some(0) },
            entries,
            sort_options: Default::default(),
            synced_from_explorer: false,
        }
    }

    /// Lightweight end-to-end state harness wiring `DisplaySession`, `TransformTracker`,
    /// `FolderNavigator`, canvas render, clipboard extraction, window title, and fake recycle bin.
    struct ViewerHarness {
        nav: FolderNavigator,
        session: DisplaySession,
        tracker: TransformTracker,
        active_base: Option<(PathBuf, Arc<RenderImage>, Vec<u32>)>,
        active_render: Option<Arc<RenderImage>>,
        window_title: String,
    }

    impl ViewerHarness {
        fn new(names: &[&str]) -> Self {
            Self {
                nav: make_nav(names),
                session: DisplaySession::default(),
                tracker: TransformTracker::default(),
                active_base: None,
                active_render: None,
                window_title: "Lumina Image Viewer".to_string(),
            }
        }

        fn begin_load(&mut self, path: PathBuf) -> u64 {
            self.session.begin_load(path)
        }

        fn complete_load(
            &mut self,
            generation: u64,
            path: PathBuf,
            render: Arc<RenderImage>,
        ) -> bool {
            let base_id = render.id;
            if !self
                .session
                .finish_load_ok(generation, path.clone(), base_id)
            {
                return false;
            }
            self.tracker.reset();
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("image");
            self.window_title = format!("{file_name} — Lumina");
            self.active_render = Some(render.clone());
            self.active_base = Some((path, render, vec![0]));
            true
        }

        fn request_rotate_cw(
            &mut self,
        ) -> Result<Option<(TransformTicket, Arc<RenderImage>)>, TransformRejectReason> {
            let Some((_, base, delays)) = self.active_base.as_ref() else {
                return Err(TransformRejectReason::NoDisplayedImage);
            };
            let mut next = self.tracker.desired;
            next.rotation = next.rotation.rotate_cw();
            let ticket_opt = self.tracker.request_checked(
                &self.session,
                self.nav.current().map(PathBuf::as_path),
                base.id,
                next,
            )?;
            match ticket_opt {
                None => {
                    self.active_render = Some(base.clone());
                    self.session.set_active_render_id(base.id);
                    Ok(None)
                }
                Some(ticket) => {
                    let built = build_transformed_render(base, delays, ticket.transform);
                    Ok(Some((ticket, built)))
                }
            }
        }

        fn commit_transform(&mut self, ticket: TransformTicket, built: Arc<RenderImage>) -> bool {
            if !self.tracker.commit(
                ticket,
                self.session.load_generation,
                self.session.displayed_base_image_id,
            ) {
                return false;
            }
            self.session.set_active_render_id(built.id);
            self.active_render = Some(built);
            true
        }

        fn simulate_paint_ok(&mut self) -> bool {
            let Some(id) = self.active_render.as_ref().map(|r| r.id) else {
                return false;
            };
            self.session.mark_paint_succeeded(id)
        }

        fn simulate_paint_fail(&mut self, image_id: ImageId, err: &str) -> bool {
            self.session.mark_paint_failed(image_id, err.to_string())
        }

        fn copy_current_image_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
            self.session
                .actionable_displayed_path(self.nav.current().map(PathBuf::as_path))?;
            let (_, base, _) = self.active_base.as_ref()?;
            extract_frame_rgba(base, 0, self.tracker.desired)
        }

        fn canvas_pixel_rgba00(&self) -> Option<(u32, u32, [u8; 4])> {
            if self.session.paint_error().is_some() || self.session.load_error.is_some() {
                return None;
            }
            let r = self.active_render.as_ref()?;
            let sz = r.size(0);
            let bytes = r.as_bytes(0)?;
            // Stored in BGRA -> convert pixel (0,0) back to RGBA for clear assertion
            Some((
                sz.width.0 as u32,
                sz.height.0 as u32,
                [bytes[2], bytes[1], bytes[0], bytes[3]],
            ))
        }

        fn delete(
            &mut self,
            key_is_held: bool,
            bin: &mut FakeRecycleBin,
        ) -> Result<DeleteOutcome, DeleteError> {
            self.session
                .delete_displayed(&mut self.nav, key_is_held, |p| bin.trash(p))
        }
    }

    #[test]
    fn test_p0_02_no_delete_while_switching_a_to_b_loading() {
        let mut nav = make_nav(&["A.jpg", "B.jpg"]);
        let mut session = DisplaySession::default();
        let mut decoder = FakeDecoder::new();
        let mut bin = FakeRecycleBin::new();

        // Load and display A
        let a = nav.current().unwrap().clone();
        let g_a = session.begin_load(a.clone());
        decoder.enqueue(g_a, a.clone());
        assert!(decoder.resolve_by_gen(&mut session, g_a, Ok(())));
        assert_eq!(
            session.actionable_displayed_path(nav.current().map(PathBuf::as_path)),
            Some(a.as_path())
        );

        // Navigate to B; B is still decoding (delayed) while canvas still shows A
        let b = nav.next().unwrap();
        let g_b = session.begin_load(b.clone());
        decoder.enqueue(g_b, b.clone());
        assert_eq!(session.displayed_path.as_deref(), Some(a.as_path()));
        assert_eq!(session.requested_path.as_deref(), Some(b.as_path()));

        // Pressing Delete (keyboard or toolbar) MUST be blocked — neither A nor B deleted
        let res = session.delete_displayed(&mut nav, false, |p| bin.trash(p));
        assert_eq!(
            res,
            Err(DeleteError::Blocked(DeleteBlockReason::StillLoading))
        );
        assert!(bin.deleted.is_empty());
        // File-bound actions (copy path / reveal / wallpaper) must also be unavailable
        assert!(
            session
                .actionable_displayed_path(nav.current().map(PathBuf::as_path))
                .is_none()
        );
    }

    #[test]
    fn test_p0_02_no_delete_or_file_action_when_decode_fails() {
        let mut nav = make_nav(&["A.jpg", "B_corrupt.jpg"]);
        let mut session = DisplaySession::default();
        let mut decoder = FakeDecoder::new();
        let mut bin = FakeRecycleBin::new();

        let b = nav.next().unwrap();
        let g_b = session.begin_load(b.clone());
        decoder.enqueue(g_b, b);
        assert!(decoder.resolve_by_gen(&mut session, g_b, Err("corrupt header")));

        assert!(session.displayed_path.is_none());
        assert!(
            session
                .actionable_displayed_path(nav.current().map(PathBuf::as_path))
                .is_none()
        );

        let res = session.delete_displayed(&mut nav, false, |p| bin.trash(p));
        assert_eq!(
            res,
            Err(DeleteError::Blocked(DeleteBlockReason::NoDisplayedImage))
        );
        assert!(bin.deleted.is_empty());
    }

    #[test]
    fn test_p0_02_fast_a_to_b_to_c_ignores_stale_b_and_deletes_only_c() {
        let mut nav = make_nav(&["A.jpg", "B.jpg", "C.jpg"]);
        let mut session = DisplaySession::default();
        let mut decoder = FakeDecoder::new();
        let mut bin = FakeRecycleBin::new();

        // Display A
        let a = nav.current().unwrap().clone();
        let g_a = session.begin_load(a.clone());
        decoder.enqueue(g_a, a);
        assert!(decoder.resolve_by_gen(&mut session, g_a, Ok(())));

        // Quickly navigate A -> B (slow) -> C (fast)
        let b = nav.next().unwrap();
        let g_b = session.begin_load(b.clone());
        decoder.enqueue(g_b, b);

        let c = nav.next().unwrap();
        let g_c = session.begin_load(c.clone());
        decoder.enqueue(g_c, c.clone());

        // C finishes first
        assert!(decoder.resolve_by_gen(&mut session, g_c, Ok(())));
        assert_eq!(session.displayed_path.as_deref(), Some(c.as_path()));

        // Stale B finishes later -> MUST be rejected
        assert!(!decoder.resolve_by_gen(&mut session, g_b, Ok(())));
        assert_eq!(session.displayed_path.as_deref(), Some(c.as_path()));

        // Deleting now removes ONLY C
        let outcome = session
            .delete_displayed(&mut nav, false, |p| bin.trash(p))
            .expect("delete C");
        assert_eq!(outcome.deleted_path, c);
        assert_eq!(bin.deleted, vec![c]);
    }

    #[test]
    fn test_p0_02_holding_delete_key_deletes_at_most_one_file() {
        let mut nav = make_nav(&["A.jpg", "B.jpg", "C.jpg"]);
        let mut session = DisplaySession::default();
        let mut decoder = FakeDecoder::new();
        let mut bin = FakeRecycleBin::new();

        let a = nav.current().unwrap().clone();
        let g_a = session.begin_load(a.clone());
        decoder.enqueue(g_a, a.clone());
        assert!(decoder.resolve_by_gen(&mut session, g_a, Ok(())));

        // Initial key press (is_held = false) deletes A and starts loading B
        let out = session
            .delete_displayed(&mut nav, false, |p| bin.trash(p))
            .expect("initial Delete deletes A");
        assert_eq!(out.deleted_path, a);
        let b = out.next_path.expect("next is B");
        let g_b = session.begin_load(b.clone());
        decoder.enqueue(g_b, b.clone());

        // Even if B loads fast while user is STILL holding Delete (is_held = true),
        // auto-repeated key events MUST NOT delete B!
        assert!(decoder.resolve_by_gen(&mut session, g_b, Ok(())));
        for _ in 0..5 {
            let held = session.delete_displayed(&mut nav, true, |p| bin.trash(p));
            assert_eq!(
                held,
                Err(DeleteError::Blocked(DeleteBlockReason::KeyHeldRepeat))
            );
        }
        assert_eq!(bin.deleted, vec![a]);
        assert_eq!(session.displayed_path.as_deref(), Some(b.as_path()));
    }

    #[test]
    fn test_p0_02_delete_last_image_invalidates_old_tasks() {
        let mut nav = make_nav(&["Only.jpg"]);
        let mut session = DisplaySession::default();
        let mut decoder = FakeDecoder::new();
        let mut bin = FakeRecycleBin::new();

        let only = nav.current().unwrap().clone();
        let g1 = session.begin_load(only.clone());
        decoder.enqueue(g1, only.clone());
        // Simulate another older in-flight task for the same file
        let g_stale = g1;
        let g2 = session.begin_load(only.clone());
        decoder.enqueue(g2, only.clone());
        assert!(decoder.resolve_by_gen(&mut session, g2, Ok(())));

        // Delete the last image
        let out = session
            .delete_displayed(&mut nav, false, |p| bin.trash(p))
            .expect("delete last image");
        assert_eq!(out.deleted_path, only);
        assert!(out.next_path.is_none());
        assert!(session.displayed_path.is_none());
        assert!(session.requested_path.is_none());
        assert_eq!(bin.deleted, vec![only]);

        // Stale task resolving after deletion MUST NOT resurrect the deleted image
        assert!(!decoder.resolve_by_gen(&mut session, g_stale, Ok(())));
        assert!(session.displayed_path.is_none());
        assert!(
            session
                .actionable_displayed_path(nav.current().map(PathBuf::as_path))
                .is_none()
        );
    }

    #[test]
    fn test_p1_02_consecutive_transforms_reject_stale_and_match_clipboard_copy() {
        // Create a 2-frame asymmetric animated BGRA RenderImage (3x2) with unique corner colors
        let mut f0 = RgbaImage::from_pixel(3, 2, Rgba([10, 20, 30, 255]));
        f0.put_pixel(0, 0, Rgba([255, 0, 0, 255])); // top-left = red
        f0.put_pixel(2, 1, Rgba([0, 255, 0, 255])); // bottom-right = green
        swap_rb_in_place(&mut f0);

        let mut f1 = RgbaImage::from_pixel(3, 2, Rgba([40, 50, 60, 255]));
        f1.put_pixel(0, 0, Rgba([0, 0, 255, 255])); // frame 1 top-left = blue
        swap_rb_in_place(&mut f1);

        let frames: SmallVec<[Frame; 1]> = smallvec::smallvec![
            Frame::from_parts(f0, 0, 0, Delay::from_numer_denom_ms(50, 1)),
            Frame::from_parts(f1, 0, 0, Delay::from_numer_denom_ms(50, 1)),
        ];
        let base_render = RenderImage::new(frames);
        let delays = vec![50, 50];

        let nav = make_nav(&["Anim.gif"]);
        let mut session = DisplaySession::default();
        let p = nav.current().unwrap().clone();
        let img_gen = session.begin_load(p.clone());
        assert!(session.finish_load_ok(img_gen, p, base_render.id));

        let mut tracker = TransformTracker::default();

        // Rapid sequence: RotateCW (90) -> RotateCW (180) -> FlipH (180 + flip_h)
        let t1 = TransformState {
            rotation: Rotation::Deg90,
            flip_h: false,
            flip_v: false,
        };
        let ticket1 = tracker
            .request_checked(
                &session,
                nav.current().map(PathBuf::as_path),
                base_render.id,
                t1,
            )
            .unwrap()
            .unwrap();

        let t2 = TransformState {
            rotation: Rotation::Deg180,
            flip_h: false,
            flip_v: false,
        };
        let ticket2 = tracker
            .request_checked(
                &session,
                nav.current().map(PathBuf::as_path),
                base_render.id,
                t2,
            )
            .unwrap()
            .unwrap();

        let t3 = TransformState {
            rotation: Rotation::Deg180,
            flip_h: true,
            flip_v: false,
        };
        let ticket3 = tracker
            .request_checked(
                &session,
                nav.current().map(PathBuf::as_path),
                base_render.id,
                t3,
            )
            .unwrap()
            .unwrap();

        // Out-of-order completion: ticket3 finishes first, then stale ticket1 & ticket2 arrive later
        let render3 = build_transformed_render(&base_render, &delays, ticket3.transform);
        assert!(tracker.commit(ticket3, img_gen, Some(base_render.id)));
        assert!(!tracker.commit(ticket1, img_gen, Some(base_render.id)));
        assert!(!tracker.commit(ticket2, img_gen, Some(base_render.id)));
        assert_eq!(tracker.applied, t3);
        assert_eq!(tracker.desired, t3);
        assert!(!tracker.is_transforming);
        assert_eq!(render3.frame_count(), 2);

        // Verify frame 1 clipboard copy RGBA matches the final transformed BGRA render frame 1
        let (cw, ch, copied_rgba) = extract_frame_rgba(&base_render, 1, tracker.desired).unwrap();
        let rendered_bgra = render3.as_bytes(1).unwrap();
        let rsz = render3.size(1);
        assert_eq!((cw, ch), (rsz.width.0 as u32, rsz.height.0 as u32));
        for (cpx, rpx) in copied_rgba
            .chunks_exact(4)
            .zip(rendered_bgra.chunks_exact(4))
        {
            assert_eq!(cpx[0], rpx[2]); // R == B-swapped
            assert_eq!(cpx[1], rpx[1]); // G
            assert_eq!(cpx[2], rpx[0]); // B == R-swapped
            assert_eq!(cpx[3], rpx[3]); // A
        }
    }

    #[test]
    fn test_p1_02_page_switch_discards_old_image_transform_and_identity_is_instant() {
        let mut nav = make_nav(&["A.png", "B.png"]);
        let mut session = DisplaySession::default();
        let id_a = dummy_image_id(1);
        let id_b = dummy_image_id(2);

        let a = nav.current().unwrap().clone();
        let g_a = session.begin_load(a.clone());
        assert!(session.finish_load_ok(g_a, a, id_a));

        let mut tracker = TransformTracker::default();
        let ticket_img_a = tracker
            .request_checked(
                &session,
                nav.current().map(PathBuf::as_path),
                id_a,
                TransformState {
                    rotation: Rotation::Deg90,
                    flip_h: false,
                    flip_v: false,
                },
            )
            .unwrap()
            .unwrap();

        // User flips to image B (generation advances and tracker resets on B commit)
        let b = nav.next().unwrap();
        let g_b = session.begin_load(b.clone());
        assert!(session.finish_load_ok(g_b, b, id_b));
        tracker.reset();
        assert!(!tracker.commit(
            ticket_img_a,
            session.load_generation,
            session.displayed_base_image_id
        ));
        assert_eq!(tracker.applied, TransformState::default());
        assert!(!tracker.is_transforming);

        // Rotating 90° then rotating back to 0° returns Ok(None) immediately and invalidates the 90° ticket
        let t_90 = tracker
            .request_checked(
                &session,
                nav.current().map(PathBuf::as_path),
                id_b,
                TransformState {
                    rotation: Rotation::Deg90,
                    flip_h: false,
                    flip_v: false,
                },
            )
            .unwrap()
            .unwrap();
        let back_to_zero = tracker
            .request_checked(
                &session,
                nav.current().map(PathBuf::as_path),
                id_b,
                TransformState::default(),
            )
            .unwrap();
        assert!(back_to_zero.is_none());
        assert!(!tracker.is_transforming);
        assert!(!tracker.commit(
            t_90,
            session.load_generation,
            session.displayed_base_image_id
        ));
    }

    #[test]
    fn test_r2_01_rotate_a_during_b_load_both_orders_preserves_canvas_clipboard_title_and_delete() {
        // Distinct pixel patterns and dimensions so A and B can never be confused:
        // A = 3x2 crimson red [220, 20, 40, 255]; B = 4x2 royal blue [20, 80, 240, 255].
        let render_a = make_solid_bgra_render(3, 2, [220, 20, 40, 255]);
        let render_b = make_solid_bgra_render(4, 2, [20, 80, 240, 255]);

        // --- Order 1: A displayed & already rotated 90° -> begin loading B (delayed) ->
        //     user tries rotating A during B load (rejected!) -> pre-switch A transform arrives
        //     BEFORE B -> then B arrives & paints ---
        let mut h = ViewerHarness::new(&["A.png", "B.png"]);
        let mut bin = FakeRecycleBin::new();
        let a_path = h.nav.current().unwrap().clone();
        let g_a = h.begin_load(a_path.clone());
        assert!(h.complete_load(g_a, a_path.clone(), render_a.clone()));
        assert!(h.simulate_paint_ok());

        // Rotate A to 90° and commit (canvas now shows 2x3 rotated A)
        let (t_a90, built_a90) = h.request_rotate_cw().unwrap().unwrap();
        assert!(h.commit_transform(t_a90, built_a90));
        assert!(h.simulate_paint_ok());
        assert_eq!(h.canvas_pixel_rgba00(), Some((2, 3, [220, 20, 40, 255])));

        // Start another rotation of A (180°) in flight right before switching to B
        let (t_a180_pre_switch, built_a180) = h.request_rotate_cw().unwrap().unwrap();

        // Switch to uncached B (delayed)
        let b_path = h.nav.next().unwrap();
        let g_b = h.begin_load(b_path.clone());

        // While B is loading:
        // 1. Old image A MUST remain paired with its 90° rotated texture & applied dimensions (no jolt!)
        assert_eq!(h.tracker.applied.rotation, Rotation::Deg90);
        assert_eq!(h.canvas_pixel_rgba00(), Some((2, 3, [220, 20, 40, 255])));
        // 2. Attempting to rotate A during B's load MUST be rejected cleanly without mutating state
        assert_eq!(
            h.request_rotate_cw().err(),
            Some(TransformRejectReason::Loading)
        );
        // 3. Pre-switch A transform completing BEFORE B arrives MUST be rejected
        assert!(!h.commit_transform(t_a180_pre_switch, built_a180.clone()));
        // 4. Delete MUST be blocked during load
        assert_eq!(
            h.delete(false, &mut bin),
            Err(DeleteError::Blocked(DeleteBlockReason::StillLoading))
        );

        // B completes and paints first frame
        assert!(h.complete_load(g_b, b_path.clone(), render_b.clone()));
        assert!(h.simulate_paint_ok());

        // Order 2 check: even if a forged/late ticket built from A's pixels with B's generation
        // arrived AFTER B completed, source_image_id verification MUST reject it!
        let forged_a_ticket = TransformTicket {
            image_generation: h.session.load_generation,
            source_image_id: render_a.id,
            transform_version: h.tracker.transform_version,
            transform: TransformState {
                rotation: Rotation::Deg180,
                flip_h: false,
                flip_v: false,
            },
        };
        assert!(!h.commit_transform(forged_a_ticket, built_a180.clone()));
        assert!(!h.commit_transform(t_a180_pre_switch, built_a180));

        // Assert ALL observable outputs belong strictly to B (never A!):
        // 1. Canvas pixels & dimensions == unrotated 4x2 blue B
        assert_eq!(h.canvas_pixel_rgba00(), Some((4, 2, [20, 80, 240, 255])));
        // 2. Clipboard copied RGBA == exact 4x2 blue B
        let (cw, ch, copied) = h.copy_current_image_rgba().expect("B clipboard copy");
        assert_eq!((cw, ch), (4, 2));
        assert_eq!(&copied[0..4], &[20, 80, 240, 255]);
        // 3. Window title == B.png — Lumina
        assert_eq!(h.window_title, "B.png — Lumina");
        // 4. Fake recycle bin deletes ONLY B.png
        let out = h.delete(false, &mut bin).expect("delete B");
        assert_eq!(out.deleted_path, b_path);
        assert_eq!(bin.deleted, vec![b_path]);
    }

    #[test]
    fn test_r2_02_paint_failure_blocks_keyboard_and_button_delete_and_ignores_stale_error() {
        let render_a = make_solid_bgra_render(4, 4, [200, 50, 50, 255]);
        let render_b = make_solid_bgra_render(6, 4, [40, 180, 90, 255]);

        let mut h = ViewerHarness::new(&["BrokenA.png", "HealthyB.png"]);
        let mut bin = FakeRecycleBin::new();

        // Load BrokenA.png (decoded OK, awaiting first GPU paint)
        let a_path = h.nav.current().unwrap().clone();
        let g_a = h.begin_load(a_path.clone());
        assert!(h.complete_load(g_a, a_path.clone(), render_a.clone()));

        // Before first GPU paint succeeds: neither keyboard nor toolbar Delete may execute
        assert_eq!(
            h.delete(false, &mut bin),
            Err(DeleteError::Blocked(DeleteBlockReason::PaintPending))
        );
        assert!(h.copy_current_image_rgba().is_none());
        assert!(bin.deleted.is_empty());

        // Inject first-frame GPU paint failure on A
        assert!(h.simulate_paint_fail(render_a.id, "D3D11 CreateTexture2D failed"));
        // Deduplicated repeat error on same image_id returns false
        assert!(!h.simulate_paint_fail(render_a.id, "D3D11 CreateTexture2D failed"));
        assert!(h.session.paint_error().is_some());
        assert!(h.canvas_pixel_rgba00().is_none());

        // Neither keyboard Delete nor toolbar Delete nor copy/transform may proceed
        assert_eq!(
            h.delete(false, &mut bin),
            Err(DeleteError::Blocked(DeleteBlockReason::PaintFailed))
        );
        assert_eq!(
            h.delete(true, &mut bin),
            Err(DeleteError::Blocked(DeleteBlockReason::KeyHeldRepeat))
        );
        assert_eq!(
            h.request_rotate_cw().err(),
            Some(TransformRejectReason::ErrorActive)
        );
        assert!(h.copy_current_image_rgba().is_none());
        assert!(bin.deleted.is_empty());

        // Switch to HealthyB.png, decode succeeds, first GPU paint succeeds
        let b_path = h.nav.next().unwrap();
        let g_b = h.begin_load(b_path.clone());
        assert!(h.complete_load(g_b, b_path.clone(), render_b.clone()));
        assert!(h.simulate_paint_ok());
        assert!(h.session.paint_error().is_none());
        assert_eq!(h.canvas_pixel_rgba00(), Some((6, 4, [40, 180, 90, 255])));

        // Late deferred paint error from old image A MUST be ignored and MUST NOT obscure B!
        assert!(!h.simulate_paint_fail(render_a.id, "late deferred error from A"));
        assert!(h.session.paint_error().is_none());
        assert!(h.session.is_paint_confirmed());
        assert_eq!(h.canvas_pixel_rgba00(), Some((6, 4, [40, 180, 90, 255])));

        // B remains fully actionable and Delete removes ONLY HealthyB.png
        let out = h.delete(false, &mut bin).expect("delete HealthyB");
        assert_eq!(out.deleted_path, b_path);
        assert_eq!(bin.deleted, vec![b_path]);
    }
}

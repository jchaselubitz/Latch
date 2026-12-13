import ChatUI
import LatchMobileKit
import SwiftUI

/// The session's real terminal, drawn natively and fed by
/// `WS /v2/sessions/{id}/terminal`.
///
/// The opening order is fixed and it matters: request the preview (which needs
/// only `observe`, so it succeeds on phones that may never attach), paint it,
/// take the attach geometry from its `cols`/`rows`, and only then attach if the
/// route asked for it. The preview and the socket are never in flight together
/// — the geometry for the attach comes from the preview, and issuing them
/// concurrently would mean guessing the size after all.
struct TerminalView: View {
    let session: SessionSummary
    /// Whether arriving here takes the session's exclusive surface from the
    /// Mac immediately. Decided by `SessionRoute.route`, never here.
    let autoAttach: Bool

    @Environment(AppModel.self) private var model

    @State private var preview: PreviewState = .loading
    @State private var terminal: TerminalSession?
    @State private var surface = SwiftTermSurface()
    @State private var coordinator: TerminalGeometryCoordinator?
    /// The grid of whatever the surface is showing: the captured pane's own
    /// grid while a still is up, the grid last sent to the pty once attached.
    /// The surface is framed at it, because bytes laid out for one grid and
    /// drawn into another wrap into nonsense. The coordinator owns the
    /// decision to resize; this only observes it.
    @State private var surfaceGrid: TerminalGrid?
    @State private var viewport: CGSize = .zero
    @State private var pump: Task<Void, Never>?
    @State private var didOpen = false
    @State private var showStealBanner = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// Set when the device-owner check refused, so the footer can say why the
    /// terminal did not open instead of the button appearing to do nothing.
    @State private var unlockRefusal: String?
    @State private var showingDetails = false
    @State private var openingConversation = false
    @State private var openingRepository = false
    @State private var confirmingStop = false
    @State private var explainingStopGrant = false

    private enum PreviewState {
        case loading
        case loaded(SessionPreview)
        /// The pane could not be read. Not fatal: attaching is still offered,
        /// because a capture that timed out says nothing about the socket.
        case failed(String)

        var value: SessionPreview? {
            if case .loaded(let preview) = self { return preview }
            return nil
        }
    }

    var body: some View {
        GeometryReader { proxy in
            content
                .onAppear { report(viewport: proxy.size) }
                .onChange(of: proxy.size) { _, size in report(viewport: size) }
        }
        .terminalKeyboardBackdrop()
        // Floating chrome in place of the navigation bar, the same as chat's:
        // back, a chip naming the session and who holds its terminal, and a
        // menu for the rest.
        .sessionChrome(
            session: currentSession,
            status: chromeStatus.label,
            showingDetails: $showingDetails,
            details: detailsActions
        ) {
            SessionChromeBar(
                title: session.headline.primary,
                status: chromeStatus.label,
                style: .terminal,
                statusIdentifier: "terminal.chrome.status",
                showDetails: { showingDetails = true }
            ) {
                moreMenu
            }
        }
        .navigationDestination(isPresented: $openingConversation) {
            ChatView(session: session)
                .pushedOverSessionColumn()
        }
        .navigationDestination(isPresented: $openingRepository) {
            RepositoryView(folder: session.cwd)
                .pushedOverSessionColumn()
        }
        .sessionStopPrompts(
            session: currentSession,
            confirming: $confirmingStop,
            explainingGrant: $explainingStopGrant
        )
        .task {
            guard !didOpen else { return }
            didOpen = true
            await open()
        }
        // Leaving the screen gives the terminal back. The connection is
        // forgotten rather than merely detached: nothing displays its state
        // once the screen is gone, and a fresh one on re-entry re-reads the
        // pane through the preview anyway.
        .onDisappear {
            pump?.cancel()
            pump = nil
            // Input goes with the connection, like the key bar does: bytes
            // typed after this screen is gone must not reach a session that
            // was given back.
            surface.onInput = { _ in }
            model.discardTerminal(for: session)
            terminal = nil
        }
        // The user changed the grid in Settings. This is the only input in the
        // whole screen that is allowed to reach the pty as a resize.
        .onChange(of: model.terminalSize) { _, _ in requestGrid() }
        .onChange(of: terminal?.state) { _, state in
            if case .attached = state {
                // The bar arrives with the surface, but the keyboard is not
                // raised: the first thing anyone does on arrival is read, and
                // a keyboard that seizes half the screen unasked would cover
                // the prompt this feature exists to show. A tap on the
                // terminal brings both up.
                surface.installKeyBar()
                if terminal?.stoleSurface == true { flashStealBanner() }
            } else {
                // The bar goes and the keyboard goes with it. A keyboard left
                // standing over a closed screen offers half the keys of a
                // terminal that is no longer there.
                surface.removeKeyBar()
                surface.setFocus(false)
            }
        }
    }

    // MARK: - Chrome

    /// The newest copy of this session the list has, so Stop disappears once
    /// the Mac reports the session ended.
    private var currentSession: SessionSummary {
        model.sessions.first { $0.id == session.id } ?? session
    }

    private var chromeStatus: TerminalChromeStatus {
        TerminalChromeStatus(state: terminal?.state)
    }

    private var stopRequest: (() -> Void)? {
        model.stopRequest(
            for: currentSession,
            confirm: { confirmingStop = true },
            explainGrant: { explainingStopGrant = true }
        )
    }

    /// A detached terminal's details lead with taking it back; the attach is
    /// the same deliberate steal the footer's button makes.
    private var detailsActions: SessionDetailsActions {
        var actions = SessionDetailsActions(
            stop: stopRequest,
            isStopping: model.stoppingSessionIDs.contains(session.id),
            repository: model.advertisesGit ? { openingRepository = true } : nil
        )
        if chromeStatus.offersReattach {
            actions.primaryTitle = terminal == nil ? "Attach" : "Reattach"
            actions.primary = { Task { await reattach() } }
        }
        return actions
    }

    private var moreMenu: some View {
        Menu {
            Button {
                Task { await loadPreview() }
            } label: {
                Label("Refresh still", systemImage: "arrow.clockwise")
            }
            .disabled(isAttached)
            .accessibilityLabel("Refresh the still")
            // Only while the live grid is not already as wide as the screen —
            // after a rotation, or an attach under Match the Mac that pans.
            // Columns only: the keyboard changes how many rows are visible,
            // and that alone is not a reason to offer a resize.
            if isAttached, surfaceGrid?.cols != fittedGrid.cols {
                Button(action: fitToScreen) {
                    Label("Fit to Screen", systemImage: "arrow.left.and.right.text.vertical")
                }
                .accessibilityHint("Resizes the session's terminal to fit this screen. The program in it redraws at the new width.")
            }
            // The default presentation is a default, not a trap: a session
            // that could be a conversation can still be opened as one from
            // here, without changing the setting for every other session.
            if chatPossible {
                Button {
                    openingConversation = true
                } label: {
                    Label("Open conversation", systemImage: "bubble.left.and.bubble.right")
                }
                .accessibilityLabel("Open the conversation instead")
            }
            if model.advertisesGit {
                Button {
                    openingRepository = true
                } label: {
                    Label("Open repository", systemImage: "arrow.triangle.branch")
                }
                .accessibilityHint("Shows this folder's Git repository")
            }
            if let link = SessionDeepLink.url(forSession: session.id) {
                Button {
                    UIPasteboard.general.url = link
                } label: {
                    Label("Copy session link", systemImage: "link")
                }
            }
            if let stop = stopRequest {
                Divider()
                Button(role: .destructive, action: stop) {
                    Label("Stop session", systemImage: "stop.circle")
                }
                .disabled(model.stoppingSessionIDs.contains(session.id))
            }
        } label: {
            FloatingControl(systemImage: "ellipsis")
                .foregroundStyle(.primary)
        }
        // A menu label otherwise takes the accent colour.
        .tint(.primary)
        .accessibilityLabel("More")
        .accessibilityIdentifier("terminal.chrome.more")
    }

    // MARK: - Screen states

    @ViewBuilder
    private var content: some View {
        switch terminal?.state {
        case .attached:
            attachedScreen
        case .connecting:
            still(over: "Taking the terminal…", dimmed: true, showProgress: true)
        case .failed(let reason):
            closedScreen(title: "The terminal connection failed.", detail: reason)
        case .closed(let reason):
            closedScreen(for: reason)
        case .interrupted(let resumable):
            interruptedScreen(resumable: resumable)
        case .idle, nil:
            previewScreen
        }
    }

    /// The transport dropped under a held surface. A valid resume capability
    /// lets the owner take it back automatically when the link returns; the
    /// gateway refuses if anyone else attached meanwhile. Without one, coming
    /// back is a deliberate Take Control. Input is never replayed.
    private func interruptedScreen(resumable: Bool) -> some View {
        VStack(spacing: 0) {
            surfaceView
            VStack(spacing: 10) {
                Text(resumable ? "Connection lost. Reconnecting…" : "Connection lost.")
                    .font(.headline)
                if terminal?.inputMayBeUndelivered == true {
                    Label("Input typed just before the drop may not have reached your Mac.", systemImage: "exclamationmark.triangle")
                        .font(.footnote)
                        .foregroundStyle(.orange)
                        .multilineTextAlignment(.center)
                }
                Text(resumable
                    ? "The terminal comes back here once the secure connection returns, unless something else has taken it."
                    : "Taking the terminal again is a new attach and takes it from whatever holds it now.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                if resumable {
                    ProgressView()
                } else {
                    Button("Take Control") { Task { await reattach() } }
                        .buttonStyle(.borderedProminent)
                }
            }
            .frame(maxWidth: .infinity)
            .padding(16)
            .background(.bar)
        }
    }

    /// Before anything has been taken. This is the whole point of the preview:
    /// a permission prompt is legible here, at the desk's own geometry, with
    /// the Mac still holding its own terminal.
    @ViewBuilder
    private var previewScreen: some View {
        switch preview {
        case .loading:
            still(over: "Reading the screen…", dimmed: true, showProgress: true)
        case .loaded(let value):
            if autoAttach, session.isRunning {
                // Auto-attach in flight. The still is what the user looks at
                // while the steal happens, not a blank screen.
                still(over: "Taking the terminal…", dimmed: true, showProgress: true)
            } else {
                stillWithFooter(
                    label: capturedLabel(value),
                    detail: unlockRefusal ?? (session.isRunning
                        ? "Attach to type. That takes the terminal from your Mac."
                        : "This session is \(session.state). Attaching may find nothing running."),
                    actionTitle: session.isRunning ? "Attach" : "Attach anyway"
                )
            }
        case .failed(let reason):
            stillWithFooter(
                label: "Could not read the screen.",
                detail: reason,
                actionTitle: "Attach"
            )
        }
    }

    /// No tap gesture of its own: the emulator's view already raises the
    /// keyboard on a tap when it is not first responder, and routes the tap to
    /// selection, mouse reporting, or a semantic-prompt click when it is. A
    /// SwiftUI recognizer layered over that would compete for the same touch
    /// and answer only the first of those cases.
    private var attachedScreen: some View {
        surfaceView
            .overlay(alignment: .top) {
                if showStealBanner {
                    BannerView(text: "Took the terminal from your Mac")
                        .transition(.move(edge: .top).combined(with: .opacity))
                }
            }
    }

    @ViewBuilder
    private func closedScreen(for reason: TerminalCloseReason?) -> some View {
        switch reason {
        case .stolen:
            closedScreen(
                title: "Your Mac took the terminal back.",
                detail: "Something attached to this session elsewhere. Reattaching takes it here again.",
                // Re-read the pane so the screen is not frozen at the last
                // byte this phone happened to receive.
                refreshesPreview: true
            )
        case .sessionExited:
            closedScreen(
                title: "This session's program exited.",
                detail: "There is nothing left to attach to.",
                actionTitle: nil
            )
        case .slowClient:
            closedScreen(
                title: "The connection could not keep up.",
                detail: "The Mac dropped this phone rather than let the session stall behind it."
            )
        case .detached:
            closedScreen(
                title: "Detached.",
                detail: "The Mac has its terminal back."
            )
        case .kernelError:
            closedScreen(
                title: "The session's terminal failed on the Mac.",
                detail: "Check the session on the Mac before reattaching."
            )
        case .resumeRefused:
            closedScreen(
                title: "The terminal could not be resumed.",
                detail: "Something else attached to this session, or the reconnect window passed. Taking control is a deliberate step and takes it from whatever holds it now.",
                actionTitle: "Take Control",
                refreshesPreview: true
            )
        case nil:
            closedScreen(
                title: "The connection closed.",
                detail: "The Mac closed it for a reason this build does not recognise."
            )
        }
    }

    private func closedScreen(
        title: String,
        detail: String,
        actionTitle: String? = "Reattach",
        refreshesPreview: Bool = false
    ) -> some View {
        VStack(spacing: 0) {
            surfaceView
            VStack(spacing: 10) {
                Text(title).font(.headline)
                Text(detail)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                if let actionTitle {
                    Button(actionTitle) { Task { await reattach() } }
                        .buttonStyle(.borderedProminent)
                }
            }
            .frame(maxWidth: .infinity)
            .padding(16)
            .background(.bar)
        }
        .task(id: refreshesPreview) {
            guard refreshesPreview else { return }
            await loadPreview()
        }
    }

    // MARK: - Pieces

    /// The surface, framed at the size its declared grid actually needs and
    /// panned over when that exceeds the viewport.
    ///
    /// The framing is not decoration. A renderer lays out whatever grid fits
    /// its bounds, so a surface merely dropped into the viewport would render
    /// ~59 columns while the pty had been told 100 — the exact mismatch the
    /// geometry rule exists to prevent. Panning is what pays for keeping the
    /// desk's grid.
    ///
    /// The surface is framed at its grid in both directions. The keyboard
    /// shortens the viewport, not the grid, so while it is up the surface
    /// scrolls vertically and is kept pinned to its bottom, where a shell
    /// prompt and an agent's input box live.
    private var surfaceView: some View {
        let grid = displayedGrid
        let fontSize = TerminalGeometry.fontSize(
            cols: grid.cols,
            viewportWidth: viewport.width,
            metrics: surface.cellMetrics
        )
        return ScrollViewReader { reader in
            ScrollView([.horizontal, .vertical]) {
                VStack(spacing: 0) {
                    SwiftTermSurfaceView(surface: surface, fontSize: fontSize, grid: grid)
                        // Deaf until attached. The emulator's view raises the
                        // keyboard on a tap of its own accord, and over a still
                        // that would be a keyboard with no key bar and nowhere
                        // for its keystrokes to go. Panning still works: only
                        // the surface stops taking touches, not the scroll view
                        // around it.
                        .allowsHitTesting(isAttached)
                    Color.clear.frame(height: 0).id(Self.surfaceBottom)
                }
                .frame(minWidth: viewport.width, minHeight: viewport.height, alignment: .topLeading)
            }
            .scrollBounceBehavior(.basedOnSize, axes: [.horizontal, .vertical])
            .defaultScrollAnchor(.bottomLeading)
            .onChange(of: viewport.height) { _, _ in
                reader.scrollTo(Self.surfaceBottom, anchor: .bottomLeading)
            }
        }
        .background(Color.black)
    }

    private static let surfaceBottom = "surface-bottom"

    /// The grid the surface is framed at: the grid its content was laid out
    /// for, not whatever `grid` would say for the current viewport. Under the
    /// fit-to-screen preference `grid` follows the viewport, and neither the
    /// keyboard nor a still captured at the Mac's width may change what the
    /// emulator lays out. Before anything is painted there is only `grid`.
    private var displayedGrid: TerminalGrid {
        surfaceGrid ?? grid
    }

    private func still(over message: String, dimmed: Bool, showProgress: Bool) -> some View {
        surfaceView
            .overlay {
                if dimmed { Color.black.opacity(0.45) }
            }
            .overlay {
                VStack(spacing: 8) {
                    if showProgress { ProgressView() }
                    Text(message).font(.footnote)
                }
                .padding(14)
                .background(.thinMaterial, in: RoundedRectangle(cornerRadius: 10))
            }
    }

    private func stillWithFooter(
        label: String,
        detail: String,
        actionTitle: String
    ) -> some View {
        VStack(spacing: 0) {
            surfaceView
            VStack(spacing: 8) {
                Text(label).font(.footnote.weight(.medium))
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                Button(actionTitle) { Task { await reattach() } }
                    .buttonStyle(.borderedProminent)
            }
            .frame(maxWidth: .infinity)
            .padding(14)
            .background(.bar)
        }
    }

    // MARK: - Opening

    /// The fixed order: preview, paint, geometry, then attach if asked.
    private func open() async {
        await loadPreview()
        guard autoAttach, session.isRunning else { return }
        await attach()
    }

    private func loadPreview() async {
        preview = .loading
        do {
            // Scrollback is a courtesy for shells; the gateway ignores it while
            // the alternate screen is up, so asking costs nothing for an agent.
            let value = try await model.previewSession(for: session, scrollbackLines: 200)
            preview = .loaded(value)
            paint(value)
        } catch {
            preview = .failed(Self.message(for: error))
        }
    }

    /// Draws the still.
    ///
    /// `reset()` first, because leftover attributes and cursor position from a
    /// previous paint bleed into a capture, and the cursor is hidden because a
    /// stray block parked wherever the content ended is the only visible
    /// artifact of a still.
    private func paint(_ value: SessionPreview) {
        if value.cols > 0, value.rows > 0 {
            surfaceGrid = TerminalGrid(cols: value.cols, rows: value.rows)
        }
        surface.reset()
        var bytes = Data("\u{1B}[?25l".utf8)
        bytes.append(Data(value.content.utf8))
        surface.feed(bytes)
    }

    /// Takes the surface, after the device owner has confirmed.
    ///
    /// The check comes first because everything below it is a steal: by the
    /// time bytes are flowing the Mac has already lost its terminal.
    private func attach() async {
        guard await model.unlockTerminal() else {
            unlockRefusal = model.terminalUnlockFailure
            return
        }
        unlockRefusal = nil
        guard let terminal = terminalSession() else { return }
        // The input half of the seam. Everything the surface produces — typed
        // characters, key-bar presses, a paste — converges on `onInput`, and
        // a terminal has no local echo: a keystroke is visible only after the
        // pty echoes it back through the output pump. Left unwired, typing
        // reaches nothing and shows nothing.
        surface.onInput = { [weak terminal] bytes in terminal?.send(bytes) }
        let grid = grid
        // A full reset between the still and the first live byte. The kernel
        // repaints the pane's current frame on attach, and letting that land on
        // top of a preview drawn at a different geometry would interleave two
        // pictures of the same pane.
        surface.reset()
        startPump(terminal)
        coordinator(for: terminal).establish(grid)
        surfaceGrid = grid
        terminal.attach(cols: grid.cols, rows: grid.rows)
    }

    /// Reattaching is another steal, so it is always something the user does.
    private func reattach() async {
        if preview.value == nil { await loadPreview() }
        await attach()
    }

    private func terminalSession() -> TerminalSession? {
        if let terminal { return terminal }
        let created = model.terminalSession(for: session)
        terminal = created
        return created
    }

    /// One consumer of the session's output, for the life of this screen.
    private func startPump(_ terminal: TerminalSession) {
        guard pump == nil else { return }
        let output = terminal.output
        pump = Task { @MainActor in
            for await data in output {
                if Task.isCancelled { return }
                surface.feed(data)
            }
        }
    }

    private func flashStealBanner() {
        // The banner slides in, or just appears with Reduce Motion on.
        let animation: Animation? = reduceMotion ? nil : .default
        withAnimation(animation) { showStealBanner = true }
        Task {
            try? await Task.sleep(for: .seconds(3))
            withAnimation(animation) { showStealBanner = false }
        }
    }

    // MARK: - Geometry

    /// The grid this screen attaches at. Derived from the preference, the
    /// preview, and — for the fit-to-screen default — the viewport at the
    /// moment of attaching. Once attached, neither the keyboard nor the
    /// orientation changes it.
    private var grid: TerminalGrid {
        TerminalGeometry.grid(
            for: model.terminalSize,
            preview: preview.value,
            viewport: viewport,
            metrics: surface.cellMetrics
        )
    }

    /// The grid that fits this screen as it is now, whatever the preference.
    private var fittedGrid: TerminalGrid {
        TerminalGeometry.readableGrid(viewport: viewport, metrics: surface.cellMetrics)
    }

    /// Whether this session could be shown as a conversation instead. It needs
    /// both a connector to drive it and a Hub to talk to; `.unknown` counts,
    /// because an older Mac that omits the field must keep behaving as it does
    /// today.
    private var chatPossible: Bool {
        guard model.surface.chat else { return false }
        switch session.connector {
        case .named, .unknown: return true
        case .none: return false
        }
    }

    private var isAttached: Bool {
        if case .attached = terminal?.state { return true }
        return false
    }

    private func coordinator(for terminal: TerminalSession) -> TerminalGeometryCoordinator {
        if let coordinator { return coordinator }
        let created = TerminalGeometryCoordinator { grid in
            surfaceGrid = grid
            terminal.resize(cols: grid.cols, rows: grid.rows)
        }
        coordinator = created
        return created
    }

    /// The visible area changed — soft keyboard, rotation, split view. It
    /// reaches the pty as nothing at all: it changes the font size and the pan
    /// extent, and the grid is not a function of it.
    private func report(viewport size: CGSize) {
        viewport = size
        coordinator?.viewportChanged(to: size)
    }

    /// A deliberate grid change, and the only path that emits a resize frame.
    private func requestGrid() {
        guard let terminal, isAttached else { return }
        coordinator(for: terminal).requestGrid(grid)
    }

    /// The deliberate "fit to phone" the geometry rule allows for: resizes the
    /// pane to the grid that fits the screen as it stands, so a terminal that
    /// pans — after a rotation, or attached under Match the Mac — can be
    /// brought back inside the edges. Like the Settings control it reflows
    /// the program once. It leaves the preference alone.
    private func fitToScreen() {
        guard let terminal, isAttached else { return }
        coordinator(for: terminal).requestGrid(fittedGrid)
    }

    private static func message(for error: Error) -> String {
        if let error = error as? LatchError {
            switch error {
            case .endpointUnavailable:
                return "This Mac is too old to show a still of the screen."
            case .http(let status, _, let reason):
                return reason.isEmpty ? "The Mac answered \(status)." : reason
            case .transport(let detail):
                return detail
            default:
                break
            }
        }
        return error.localizedDescription
    }
}

/// A still of the pane with nothing behind it — no socket, no keyboard, no way
/// to type. It exists for the screens that explain why this phone cannot
/// attach: an observing phone may *read* the pane, so the screen saying it
/// cannot type can still show what it cannot type at.
struct TerminalStillView: View {
    let session: SessionSummary

    @Environment(AppModel.self) private var model
    @State private var surface = SwiftTermSurface()
    @State private var failure: String?
    /// The captured pane's own grid, so the still is laid out the way the
    /// pane was. Until it arrives there is nothing to lay out.
    @State private var grid = TerminalGeometry.minimumGrid

    var body: some View {
        // Fitted to the width it is given and pinned to the leading edge. A
        // grid wider than the smallest font can fit is clipped on the right
        // rather than centred and clipped on both sides.
        GeometryReader { proxy in
            SwiftTermSurfaceView(
                surface: surface,
                fontSize: TerminalGeometry.fontSize(
                    cols: grid.cols,
                    viewportWidth: proxy.size.width,
                    metrics: surface.cellMetrics
                ),
                grid: grid
            )
            .frame(width: proxy.size.width, height: proxy.size.height, alignment: .topLeading)
            .clipped()
        }
        // A still with nothing behind it: it must not raise a keyboard.
        .allowsHitTesting(false)
        .background(Color.black)
        .overlay {
            if let failure {
                Text(failure)
                    .font(.footnote)
                    .padding(12)
                    .background(.thinMaterial, in: RoundedRectangle(cornerRadius: 10))
            }
        }
        .task {
            do {
                let preview = try await model.previewSession(for: session)
                if preview.cols > 0, preview.rows > 0 {
                    grid = TerminalGrid(cols: preview.cols, rows: preview.rows)
                }
                surface.reset()
                surface.feed(Data("\u{1B}[?25l".utf8) + Data(preview.content.utf8))
            } catch {
                failure = "Could not read the screen."
            }
        }
    }
}

private extension TerminalView {
    func capturedLabel(_ preview: SessionPreview) -> String {
        "Still of the screen · \(preview.cols)×\(preview.rows)"
    }
}

import QtQuick 2.6
import Sailfish.Silica 1.0
import QtMultimedia 5.4
import Nemo.Notifications 1.0
import Nemo.KeepAlive 1.2
import Nemo.Configuration 1.0
import Nemo.Ngf 1.0
import "pages"

ApplicationWindow {
    id: app

    // Custom cover (обложка): the last agent answer + two quick actions
    // (CoverPage.qml). Defined inline below so it closes over `app`.
    cover: coverComponent

    // Playback is NOT cut when the app is minimized: TTS keeps speaking in the
    // background (KeepAlive below keeps the process up while it speaks) and the
    // cover's second action turns into "stop" for as long as TTS is active.
    // NOTE: `onClosing` is NOT usable on Silica's ApplicationWindow (private
    // Window) — assigning it yields a blank window (the old RAII "silence on
    // leave" via applicationActive is gone on purpose: it swapped the app for
    // the cover and killed the speech mid-answer).

    // Source of truth for the feed (plain JS array; poll() builds it with
    // concat/slice). The ListView does NOT use it directly — it is mirrored
    // into `chatModel` incrementally (see syncModel) so the view never resets
    // its scroll position. Replacing the whole array as the ListView model
    // (e.g. on every streamed delta) destroyed all delegates and jumped to top.
    property var messages: []
    // True while the shown session is being compacted (server-driven; read
    // from the bridge each poll). Drives the activity banner above the chat.
    property bool compactionActive: false
    ListModel { id: chatModel }
    property alias chatModel: chatModel
    onMessagesChanged: app.syncModel(app.messages)
    // The model `messages` is mirrored into: the chat's, or the top subagent
    // page's. Each page below keeps the lines it showed (see openSubsession).
    property var feedTarget: chatModel

    // Mirror the plain `messages` array into the ListModel incrementally:
    // update changed items in place (setProperty), append the tail, drop the
    // excess. The ListView then keeps its scroll position — unlike swapping the
    // whole array model, which resets to the top on every update.
    function syncModel(next) {
        var n = next.length
        var m = app.feedTarget
        while (m.count > n)
            m.remove(m.count - 1)
        for (var i = 0; i < n; i++) {
            if (i < m.count) {
                if (m.get(i).text !== next[i])
                    m.setProperty(i, "text", next[i])
            } else {
                m.append({ "text": next[i] })
            }
        }
    }
    property string statusText: app.kServerStatusConnecting
    // Part-id of the newest live answer or reasoning line: the one bubble that
    // may still grow while the session is busy. A finished part keeps its
    // `[[p:<id>]]` in the feed for good, so the marker alone does not tell.
    // The last push of a run can be drained in the same poll that sees the
    // session go idle, so the id is cleared when the next run starts, not
    // when one ends; until then the bubble is not live because nothing is busy.
    property string livePartId: ""
    property string inputMode: inputModeSetting.value !== undefined
                               ? inputModeSetting.value : "text_ptt"
    property var sessions: []
    property var todos: []
    property var models: []
    // True once the worker has delivered at least one model catalog snapshot
    // (the bridge starts with an empty string, which is not a loaded catalog).
    property bool modelsLoaded: false
    // True once the catalog has stopped changing for a settle interval. On
    // startup/login opencode first serves a generic catalog (all models under
    // provider "opencode") and only then replaces it with the account catalog
    // (which has e.g. "opencode-go"). Do not show a model warning during that
    // transition.
    property bool modelsSettled: false
    property string currentSessionId: ""
    // True while the session tail is reverted (worker control line [[reverted]]1):
    // shows the "Restore reverted messages" banner above the input.
    property bool reverted: false
    // How tool calls are shown in the transcript. Mirrors the official TUI
    // (Settings → Session → Tool calls): "show" (name + argument), "minimal"
    // (name only) or "hide" (no tool rows). Stored globally, like the TUI key.
    property string toolCalls: toolCallsSetting.value !== undefined
                               ? toolCallsSetting.value : "show"
    // True only in a debug build: enables the mock buttons (errors/permissions).
    readonly property bool devTools: bridge !== undefined
                                     && bridge.dev_tools()
    // Position of the dictation (PTT) button. The default depends on the mode:
    // in voice-only it is the center (most natural), in text+PTT — left.
    property string pttPosition: pttPositionSetting.value !== undefined
                                 ? pttPositionSetting.value
                                 : (app.inputMode === "voice" ? "center" : "left")
    property string ttsMode: ttsModeSetting.value !== undefined
                             ? ttsModeSetting.value : "button"
    property bool soundOnFinish: soundOnFinishSetting.value !== undefined
                                 ? soundOnFinishSetting.value : true
    property bool soundOnPermission: soundOnPermissionSetting.value !== undefined
                                        ? soundOnPermissionSetting.value : true
    property Component sessionNameDialog: sessionNameDialogComponent
    property Component sessionNameDialogComp: sessionNameDialogComponent
    property Component sessionSettingsPageComponent: sessionSettingsPageComponent
    property bool sendImmediately: sendImmediatelySetting.value !== undefined
                                   ? sendImmediatelySetting.value : false
    // Settings → Input & Voice: whether the composer stays open while the agent
    // works (on by default; off restores the locked composer), and what a
    // message sent meanwhile does: steer the running turn or queue the next.
    property bool sendWhileBusy: sendWhileBusySetting.value !== false
    property string busyDelivery: busyDeliverySetting.value === app.kDeliveryQueue
                                  ? app.kDeliveryQueue : app.kDeliverySteer
    // OpenCode Console device-login state (worker → QML): {state,url,code,message}.
    property var consoleLogin: ({ "state": "idle", "url": "", "code": "", "message": "" })
    // True while an OpenCode credential (Console sign-in or API key) is stored
    // on the server. Read from the worker's connected-provider cache each poll,
    // so the signed-in state survives app launches without re-authenticating.
    property bool opencodeConnected: false
    // Verification URL already opened in the browser (auto-open only once).
    property string consoleLoginOpenedUrl: ""
    // ── Worker ↔ QML protocol markers ─────────────────────────────────────────
    // Mirror of opencode-client/src/markers.rs. Change both files in sync:
    // conditions compare via these constants, never via raw strings — this
    // removes a whole class of bugs (there used to be substring(0,8) against
    // the 9-char [[think]]).
    readonly property string kTsOpen: "[[t:"
    readonly property string kTsClose: "]]"
    readonly property string kThinkTag: "[[think]]"
    // Live reasoning chunk (`[[thinklive]]<text>`): the worker streams model
    // reasoning deltas; QML replaces the trailing [[think]] bubble in place.
    readonly property string kThinkLiveTag: "[[thinklive]]"
    // Live answer chunk (`[[answerlive]]<text>`): the worker streams deltas of
    // every answer text part; QML grows/replaces the trailing answer bubble in
    // place so the answer is visible while the model types.
    readonly property string kAnswerLiveTag: "[[answerlive]]";
    readonly property string kUserPrefix: ">>> "
    // One line per attached file under a user message (mirror of
    // opencode-proto ATTACHMENT_PREFIX / user_text_with_attachments).
    readonly property string kAttachmentPrefix: "📎 "
    // Model input kinds (`capabilities.input` from the server).
    readonly property string kInputImage: "image"
    readonly property string kInputPdf: "pdf"
    readonly property string kInputVideo: "video"
    readonly property string kSttTag: "[[stt]]"
    readonly property string kTtsTag: "[[tts]]"
    readonly property string kTtsStopTag: "[[ttsstop]]"
    readonly property string kSttDoneTag: "[[sttdone]]"
    // Revert/fork plumbing (mirror of markers.rs): `kMsgIdOpen` closes the
    // message-id marker appended to a user line `…[[m:<id>]]`; `kRevertedTag`
    // is a control line `[[reverted]]<0|1>` carrying the session revert flag.
    readonly property string kMsgIdOpen: "[[m:"
    readonly property string kRevertedTag: "[[reverted]]"
    // A cancelled prompt's text, back to the composer (`[[draft]]<text>`).
    readonly property string kRestoreDraftTag: "[[draft]]"
    // Control line `[[clearfeed]]`: drop the whole visible transcript. The
    // worker emits it just before loading a session's history, on an open
    // and after the server reported the session was compacted, so the
    // loaded history replaces the feed instead of being appended to it.
    readonly property string kClearFeedTag: "[[clearfeed]]"
    // Live-line part-id marker (mirror of markers.rs PART_ID_OPEN): a live
    // answer/reasoning line ends with `[[p:<partID>]]`. QML edits the bubble
    // carrying that id in place — wherever it sits in the feed (see
    // `partIdOf`/`liveIndexOf`), so an interleaved tool row can no longer
    // duplicate the final answer.
    readonly property string kPartIdOpen: "[[p:"
    // Inline tool call (mirror of markers.rs): one feed line per tool call,
    // `[[tool]]<callID>\u001f<name>\u001f<status>\u001f<text>\u001f<session>`,
    // replaced in place as the call moves running → completed/error
    // (TUI-style). `session` is the child session a subagent runs in, or "".
    readonly property string kToolTag: "[[tool]]"
    // The tool that starts a subagent (mirror of keys::SUBAGENT_TOOL).
    readonly property string kSubagentTool: "subagent"
    // Model switch divider `[[modelswitch]]<provider>\u001f<model>\u001f<variant>`
    // (mirror of opencode-proto MODEL_SWITCH_TAG).
    readonly property string kModelSwitchTag: "[[modelswitch]]"
    // Server daemon connection statuses (mirror of markers.rs STATUS_*).
    readonly property string kServerStatusConnecting: "connecting"
    readonly property string kServerStatusIdle: "idle"
    readonly property string kServerStatusBusy: "busy"
    // Pending-inbox entry states (markers.rs INBOX_STATE_*).
    readonly property string kInboxStateSending: "sending"
    readonly property string kInboxStatePending: "pending"
    readonly property string kInboxStatePaused: "paused"
    readonly property string kInboxStateCancelling: "cancelling"
    readonly property string kInboxStateFailed: "failed"
    // Delivery modes (Session.Inbox.Delivery).
    readonly property string kDeliverySteer: "steer"
    readonly property string kDeliveryQueue: "queue"
    readonly property string kServerStatusError: "error"
    readonly property string kServerStatusRetryPrefix: "retry|"
    // Tool statuses (mirror of types/tool.rs STATUS_*).
    readonly property string kStatusRunning: "running"
    readonly property string kStatusCompleted: "completed"
    readonly property string kStatusError: "error"
    // i18n tokens (worker sends a translation KEY; QML resolves qsTr): see
    // opencode-client/src/i18n.rs. `[[s:KEY]]` — service notice,
    // `[[e:KEY]]` — error (red bubble + notification), args after \u001f.
    readonly property string kSvcOpen: "[[s:"
    readonly property string kErrOpen: "[[e:"
    // Quiet error token: same error payload, rendered as a red bubble but
    // WITHOUT a new notification/sound (reloaded session-history errors).
    readonly property string kQuietErrOpen: "[[q:"
    readonly property string kErrModeReport: "report"
    readonly property string kErrModeGuidance: "guidance"
    readonly property string kTagClose: "]]"
    readonly property string kArgSep: "\u001f"
    // Bubble markers (built by QML for system styling; the worker itself
    // never sends them). kErrTag — error (red), kSvcTag — service notice.
    readonly property string kErrTag: "[[e]]"
    readonly property string kSvcTag: "[[s]]"
    // Compact banner label. qsTr is resolved HERE (context "harbour-opencode",
    // where the translation lives); ChatPage only reads the ready string.
    readonly property string kCompactingNotice: qsTr("Compacting history…")
    // Safety cap for a single feed bubble (display): a bloated single answer
    // must not wedge the main thread's rich-text layout on every feed rebuild.
    readonly property int kFeedBodyCap: 60000
    // Escape regex special characters (built from the marker constants).
    function reEscape(s) {
        return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
    }
    // Timestamp regexp `[[t:<ms>]]`, built from the constants (markers.rs:
    // proto_line). Group 1 — milliseconds. Conditions/slices go through the
    // constants, never raw strings.
    readonly property var tsRe: new RegExp(
        "^" + reEscape(app.kTsOpen) + "(\\d+)" + reEscape(app.kTsClose))
    // Strip `[[t:<ms>]]` from the start of a feed line.
    function stripTs(s) {
        return s.replace(app.tsRe, "")
    }
    // MessageID carried by a user line (`…[[m:<id>]]`), or "" when absent.
    function msgIdOf(line) {
        var b = app.stripTs(line)
        var i = b.indexOf(app.kMsgIdOpen)
        if (i < 0)
            return ""
        var j = b.indexOf(app.kTagClose, i + app.kMsgIdOpen.length)
        if (j < 0)
            return ""
        return b.substring(i + app.kMsgIdOpen.length, j)
    }
    // User-line body without the trailing `[[m:<id>]]` marker.
    function stripMsgId(b) {
        var i = b.indexOf(app.kMsgIdOpen)
        if (i < 0)
            return b
        var j = b.indexOf(app.kTagClose, i + app.kMsgIdOpen.length)
        if (j < 0)
            return b
        return b.substring(0, i) + b.substring(j + app.kTagClose.length)
    }
    // Feed line starts exactly with the marker-prefix (timestamp excluded).
    function lineIs(line, tag) {
        return line.indexOf(tag) === 0
    }
    // callID carried by an inline tool line (`[[tool]]<callID>\u001f…`), or "".
    function toolCallId(line) {
        var b = app.stripTs(line)
        if (!app.lineIs(b, app.kToolTag))
            return ""
        var rest = b.substring(app.kToolTag.length)
        var i = rest.indexOf(app.kArgSep)
        return i < 0 ? rest : rest.substring(0, i)
    }
    // "Switched to Claude Opus 4.8 · Anthropic · High" for a divider line.
    function modelSwitchText(line) {
        var b = app.stripTs(line)
        if (!app.lineIs(b, app.kModelSwitchTag))
            return ""
        var f = b.substring(app.kModelSwitchTag.length).split(app.kArgSep)
        var pid = f[0] || "", mid = f[1] || "", variant = f[2] || ""
        var info = app.modelInfo(pid, mid)
        var s = (info ? info.modelName : mid) + " · " + app.providerTitle(pid)
        if (variant !== "" && variant !== app.kVariantDefault)
            s += " · " + app.variantLabel(variant)
        return qsTr("Switched to %1").arg(s)
    }
    // Field `idx` of an inline tool line body (0=callID, 1=name, 2=status, 3=text,
    // 4=child session).
    function toolField(line, idx) {
        var b = app.stripTs(line)
        if (!app.lineIs(b, app.kToolTag))
            return ""
        var parts = b.substring(app.kToolTag.length).split(app.kArgSep)
        return parts[idx] !== undefined ? parts[idx] : ""
    }
    // Part-id of a live answer/reasoning line (`…[[p:<id>]]`), or "".
    function partIdOf(line) {
        if (line === undefined || line === null)
            return ""
        var i = line.indexOf(app.kPartIdOpen)
        if (i < 0)
            return ""
        var j = line.indexOf(app.kTagClose, i + app.kPartIdOpen.length)
        if (j < 0)
            return ""
        return line.substring(i + app.kPartIdOpen.length, j)
    }
    // Display body without the trailing part-id marker.
    function stripPartId(b) {
        if (b === undefined || b === null)
            return ""
        var i = b.indexOf(app.kPartIdOpen)
        if (i < 0)
            return b
        var j = b.indexOf(app.kTagClose, i + app.kPartIdOpen.length)
        if (j < 0)
            return b
        return b.substring(0, i) + b.substring(j + app.kTagClose.length)
    }
    // Index of the feed line whose part-id equals `partId` (tail-first), or -1.
    // `partId === ""` never matches (id-less lines are history/plain, not live).
    // The live merge edits the bubble with this id IN PLACE — wherever it sits —
    // so a tool row landing between deltas and the text-end re-push can no
    // longer duplicate the final answer (the old positional heuristic did).
    function liveIndexOf(acc, partId) {
        if (partId === "" || acc === undefined || acc === null)
            return -1
        for (var i = acc.length - 1; i >= 0; i--) {
            if (app.partIdOf(acc[i]) === partId)
                return i
        }
        return -1
    }
    // Millisecond ts from `[[t:<ms>]]`, or current time if missing.
    function msOf(line) {
        var m = app.tsRe.exec(line)
        return m ? m[1] : String(Date.now())
    }
    // Translate a worker i18n token into a display string using the app's
    // active language (qsTr/.ts). Service: `[[s:KEY\u001fARG…]]`.
    // Error: `[[e:CODE\u001fMODE\u001fKEY\u001fARG…]]`; in `report` mode
    // append the stable error code and ask the user to report it, while
    // `guidance` mode shows only the actionable message.
    function trSvc(tag, token) {
        var end = token.indexOf(app.kTagClose, tag.length)
        var inner = token.substring(tag.length, end > 0 ? end : token.length)
        var parts = inner.split(app.kArgSep)
        var isError = tag === app.kErrOpen || tag === app.kQuietErrOpen
        var keyIndex = isError ? 2 : 0
        var text = qsTr(parts[keyIndex] || "")
        for (var i = keyIndex + 1; i < parts.length && i - keyIndex <= 9; i++)
            text = text.split("%" + (i - keyIndex)).join(parts[i])
        if (isError && parts[1] === app.kErrModeReport) {
            var code = parts[0] || ""
            if (code !== "")
                text += "\n" + qsTr("Error code: %1. Please report this code to the developer.").arg(code)
        }
        return text
    }
    // Whether to show the model's "thinking" ([[think]] lines) in the feed,
    // not just final answers. Enabled by default. This is a client DISPLAY
    // setting (unlike the session mode), so it lives in the global settings,
    // not in the settings of a particular session.
    property bool showReasoning: showReasoningSetting.value !== undefined
                                 ? showReasoningSetting.value : true

    // App-wide text size: every explicit font size in our pages goes through
    // fs(), so one factor (80–160 %) scales the chat, lists and settings.
    readonly property real fontScaleMin: 0.8
    readonly property real fontScaleMax: 1.6
    property real fontScale: {
        var v = Number(fontScaleSetting.value)
        if (isNaN(v) || v <= 0)
            return 1.0
        return Math.max(fontScaleMin, Math.min(fontScaleMax, v))
    }
    function fs(px) { return Math.round(px * app.fontScale) }
    function setFontScale(v) {
        fontScaleSetting.value = Math.max(fontScaleMin, Math.min(fontScaleMax, v))
        fontScaleSetting.sync()
    }
    // Size of the per-message icons (copy, speaker, code copy): its own
    // factor (60–160 %), set with the Icon size slider in Settings.
    readonly property real iconScaleMin: 0.6
    readonly property real iconScaleMax: 1.6
    property real iconScale: {
        var v = Number(iconScaleSetting.value)
        if (isNaN(v) || v <= 0)
            return 1.0
        return Math.max(iconScaleMin, Math.min(iconScaleMax, v))
    }
    function setIconScale(v) {
        iconScaleSetting.value = Math.max(iconScaleMin, Math.min(iconScaleMax, v))
        iconScaleSetting.sync()
    }
    // Per-bubble buttons and the thinking/answer captions.
    property bool showCopyButton: showCopyButtonSetting.value !== false
    property bool showSpeakButton: showSpeakButtonSetting.value !== false
    property bool labelRoles: labelRolesSetting.value !== false
    property bool expandThinking: expandThinkingSetting.value === true
    function setShowCopyButton(v) { showCopyButtonSetting.value = !!v; showCopyButtonSetting.sync() }
    function setShowSpeakButton(v) { showSpeakButtonSetting.value = !!v; showSpeakButtonSetting.sync() }
    function setLabelRoles(v) { labelRolesSetting.value = !!v; labelRolesSetting.sync() }
    function setExpandThinking(v) { expandThinkingSetting.value = !!v; expandThinkingSetting.sync() }
    // Per-session chat mode: `{ "<sessionID>": "build"|"plan" }`. The mode is a
    // property of each session (agent: build — active work, plan —
    // planning); the choice is stored per session and applied when it is
    // opened (see sessionMode/setSessionMode and its use in poll()).
    property var sessionModes: sessionModesSetting.value
                               ? JSON.parse(sessionModesSetting.value)
                               : ({})
    // Sessions whose saved mode has already been applied (we don't poke the
    // server again on every poll with the same agent switch).
    property var sessionModesApplied: ({})
    // Pending agent permission requests
    // (`[{id,sessionID,action,resources,message,save,source,options}]`).
    // The worker reconciles the list with the server, so it is the source of
    // truth: a request is shown while the server still waits for an answer.
    property var pendingPermissions: []
    // The last failed answer (the card stays on screen and shows the reason).
    property string permissionError: ""
    // Saved ("always allow") rules of the server
    // (`[{id,action,resource,projectID}]`).
    property var savedPermissions: []
    // Mirror of the policy names in `permission_policy.rs`.
    readonly property string kPolicyDefault: "default"
    readonly property string kPolicyAskRemember: "ask"
    readonly property string kPolicyAskEach: "each"
    readonly property string kPolicyEssential: "essential"
    readonly property string kPolicyAllow: "allow"
    // Global opencode permission policy from config (read/write via bridge).
    property var globalPermissionPolicy: ({
        "policy": app.kPolicyDefault,
        "configPath": "",
        "writable": true,
        "warning": "",
        "restartRequired": false
    })
    readonly property bool permissionAskEach: globalPermissionPolicy
        && globalPermissionPolicy.policy === kPolicyAskEach
    function refreshGlobalPermissionPolicy() {
        var raw = bridge.permission_policy_json()
        if (raw) {
            try {
                globalPermissionPolicy = JSON.parse(raw)
            } catch (e) {
                console.log("refreshGlobalPermissionPolicy parse error", e, raw)
            }
        }
    }
    function revokeSavedPermissionsForAskEach() {
        var list = app.savedPermissions || []
        for (var i = 0; i < list.length; i++) {
            if (list[i] && list[i].id)
                app.removeSavedPermission(list[i].id)
        }
    }
    function setGlobalPermissionPolicy(policy) {
        var raw = bridge.set_permission_policy(policy)
        if (raw) {
            try {
                globalPermissionPolicy = JSON.parse(raw)
                if (globalPermissionPolicy.policy === app.kPolicyAskEach)
                    app.revokeSavedPermissionsForAskEach()
            } catch (e) {
                console.log("setGlobalPermissionPolicy parse error", e, raw)
            }
        }
    }
    // The optional reason sent with the answer (the model sees it).
    property string permissionReason: ""
    // Granting "Allow once": true if the request is really new
    // (so the sound fires only for newly appeared ones).
    property var knownPermissionIds: []
    // Pending forms from the model (`[{id,sessionID,title,fields:[…]}]`).
    // The worker reconciles the list with the server, so it is the source of
    // truth: a form is shown while the server still waits for its answer.
    property var pendingForms: []
    // Prompts of the shown session not yet in its history
    // (`[{id, text, files, delivery, state, error}]`, display order). The
    // worker reconciles it with the server; a prompt enters the chat only
    // when the server delivers it.
    property var pendingInbox: []
    // The id of the form shown right now (a new id = a new form arrived).
    property string currentFormId: ""
    property bool formOverlayVisible: false
    // The fields of the current form (kept apart from `pendingForms`: the poll
    // replaces the list every second, and that must not rebuild the form).
    property var formFieldsCache: []
    // The answers of the current form: `{fieldKey: value}` — the value is a
    // string, a number, a boolean or an array of strings (as the server wants).
    property var formAnswers: ({})
    // The own answers typed by the user: `{fieldKey: text}` (for the fields
    // that allow a custom value).
    property var formCustom: ({})
    // The last validation error (shown above the buttons).
    property string formError: ""
    property bool sttModelReady: false
    // opencode working directory (setting). Loaded from bridge.settings_json().
    property string workdir: ""
    property bool ttsModelReady: chosenTts !== ""

    // For detecting the "agent busy → free" transition.
    property bool wasBusy: false
    // The session a subagent page's open or close switched to, until the
    // worker shows it: till then the status read is the previous session's.
    property string awaitedSession: ""

    // System sounds for notifications (scanned by the worker, `[{name,path}]`).
    property var sounds: []
    // Selected notification sound (saved in DConf settings).
    property string dingSound: dingSetting.value

    // Voice module: status from the worker (`voice_status_json`).
    property var voiceModels: []
    property variant voiceLangOptions: [ { id: "auto", name: "Auto (detect)" } ]
    property string chosenStt: ""
    property string chosenTts: ""
    property string voiceLang: "auto"
    // Whether the microphone is recording (PTT toggle).
    property bool recording: false
    // Whether speech recognition is running after the recording stopped.
    property bool recognizing: false
    // Whether the answer is being spoken (to show the "stop" button).
    property bool ttsPlaying: false
    // Text of the bubble currently being synthesised/spoken (for the loader
    // on the corresponding TTS button). Empty string — we speak nothing.
    property string speakingBubble: ""
    // Whether speech synthesis is in progress: the command was sent to the
    // worker, the WAV is not in the queue yet (the quietest phase, where feedback matters).
    property bool ttsSynth: false
    // Path of the WAV currently loaded in ttsPlayer. The worker owns the queue
    // and sends one file at a time; when playback stops we ack this path back
    // (voice_tts_played) so the worker releases the next item.
    property string ttsCurrentPath: ""

    // Protocol constants of the voice module.
    // The commands mirror `voice::cmd` in src/voice.rs, the engines — `voice::engine`,
    // the phases — `voice::Phase` (as_str). They may only be changed on both sides.
    // Note: QML forbids property names starting with an uppercase letter — lowercase only.
    readonly property string cmdLang: "voice_lang"
    readonly property string cmdSelectStt: "voice_select_stt"
    readonly property string cmdSelectTts: "voice_select_tts"
    readonly property string cmdDownload: "voice_download"
    readonly property string cmdDownloadCancel: "voice_download_cancel"
    readonly property string cmdDelete: "voice_delete"
    readonly property string cmdRecordStart: "voice_record_start"
    readonly property string cmdRecordStop: "voice_record_stop"
    readonly property string cmdStt: "voice_stt"
    readonly property string cmdTts: "voice_tts"
    readonly property string cmdTtsMode: "voice_tts_mode"
    readonly property string cmdTtsCancel: "voice_tts_cancel"
    readonly property string cmdTtsPlayed: "voice_tts_played"
    readonly property string cmdCatalogUpdate: "voice_catalog_update"
    readonly property string engineStt: "stt_whisper"
    readonly property string engineTts: "tts_piper"
    readonly property string stateDownloading: "downloading"
    readonly property string stateError: "error"

    // Protocol constants of the permission reply — must equal the serde names
    // of `PermissionReplyKind` in src/types/event.rs (lowercase).
    readonly property string replyOnce: "once"
    readonly property string replyAlways: "always"
    readonly property string replyReject: "reject"

    // Request to switch the carousel page (0..3).
    signal requestPage(int index)

    // Recognised speech text that should be shown in the chat input field.
    signal dictated(string text)

    ConfigurationValue {
        id: dingSetting
        key: "/apps/harbour-opencode/dingSound"
    }
    // ── Chat display settings (Settings → Chat display) ──
    ConfigurationValue {
        id: fontScaleSetting
        key: "/apps/harbour-opencode/fontScale"
        defaultValue: 1.0
    }
    ConfigurationValue {
        id: iconScaleSetting
        key: "/apps/harbour-opencode/iconScale"
        defaultValue: 1.0
    }
    ConfigurationValue {
        id: showCopyButtonSetting
        key: "/apps/harbour-opencode/showCopyButton"
        defaultValue: true
    }
    ConfigurationValue {
        id: showSpeakButtonSetting
        key: "/apps/harbour-opencode/showSpeakButton"
        defaultValue: true
    }
    ConfigurationValue {
        id: labelRolesSetting
        key: "/apps/harbour-opencode/labelThinkingAndAnswers"
        defaultValue: true
    }
    ConfigurationValue {
        id: expandThinkingSetting
        key: "/apps/harbour-opencode/expandThinking"
        defaultValue: false
    }
    ConfigurationValue {
        id: pttVibrateSetting
        key: "/apps/harbour-opencode/pttVibrate"
        defaultValue: true
    }
    property bool pttVibrate: pttVibrateSetting.value !== false

    // PTT haptics via NGF (the same path the system keyboard uses). "strong"
    // is 66 ms on this device's vibrator — clearly perceptible, unlike the
    // ~10 ms PressWeak tick that ThemeEffect mapped to.
    NonGraphicalFeedback {
        id: pttFeedback
        event: "vibra"
        properties: [
            NgfProperty { name: "haptic.effect"; value: "strong" }
        ]
    }

    ConfigurationValue {
        id: inputModeSetting
        key: "/apps/harbour-opencode/inputMode"
    }
    ConfigurationValue {
        id: toolCallsSetting
        key: "/apps/harbour-opencode/toolCalls"
    }
    ConfigurationValue {
        id: pttPositionSetting
        key: "/apps/harbour-opencode/pttPosition"
    }
    ConfigurationValue {
        id: ttsModeSetting
        key: "/apps/harbour-opencode/ttsMode"
    }
    ConfigurationValue {
        id: soundOnFinishSetting
        key: "/apps/harbour-opencode/soundOnFinish"
    }
    ConfigurationValue {
        id: soundOnPermissionSetting
        key: "/apps/harbour-opencode/soundOnPermission"
    }
    ConfigurationValue {
        id: sendImmediatelySetting
        key: "/apps/harbour-opencode/sendImmediately"
    }
    ConfigurationValue {
        id: sendWhileBusySetting
        key: "/apps/harbour-opencode/sendWhileBusy"
    }
    ConfigurationValue {
        id: busyDeliverySetting
        key: "/apps/harbour-opencode/busyDelivery"
    }
    ConfigurationValue {
        id: showReasoningSetting
        key: "/apps/harbour-opencode/showReasoning"
    }
    // Per-session mode registry: JSON string `{"<sessionID>":"build"|"plan",...}`.
    ConfigurationValue {
        id: sessionModesSetting
        key: "/apps/harbour-opencode/sessionModes"
    }

    // Keep the process alive while the agent works OR speech is being
    // synthesised/played (otherwise Sailfish puts it to sleep in the background
    // and the answer being read out stops mid-sentence when minimized).
    KeepAlive {
        id: agentKeepAlive
        enabled: app.statusBase(app.statusText) === "busy"
                 || app.ttsPlaying || app.ttsSynth
    }

    // Pool of "dings": SoundEffect cannot be restarted while playing, so
// on each call we take the next free slot (rotation).
    property int dingSlot: 0
    SoundEffect { id: ding1; source: app.dingSound }
    SoundEffect { id: ding2; source: app.dingSound }
    SoundEffect { id: ding3; source: app.dingSound }
    SoundEffect { id: ding4; source: app.dingSound }

    Notification {
        id: notify
        appName: "opencode"
        urgency: Notification.Normal
        expireTimeout: 6000
    }

    // Transient "copied to clipboard" feedback. IMPORTANT: this Silica module
    // has NO `Toast`/`InfoBanner` types (both fail with "is not a type" and
    // cause a white screen) — so the banner is a plain Rectangle+Label built
    // from guaranteed-available primitives only.
    Rectangle {
        id: copyToast
        visible: false
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        anchors.bottomMargin: Theme.paddingLarge
        radius: Theme.paddingMedium
        color: Qt.rgba(0.05, 0.05, 0.10, 0.92)
        width: copyToastTxt.implicitWidth + 2 * Theme.paddingMedium
        height: copyToastTxt.implicitHeight + Theme.paddingSmall
        Label {
            id: copyToastTxt
            anchors.centerIn: parent
            text: copyToast.bannerText
            color: Theme.highlightColor
            font.pixelSize: app.fs(Theme.fontSizeSmall)
        }
        property string bannerText: ""
        Timer {
            id: copyToastTimer
            interval: 1300
            repeat: false
            onTriggered: copyToast.visible = false
        }
    }

    // Prominent confirmation banner used for account verification and other
    // important one-shot successes. Separate from the small copy toast: this
    // one is wider, wraps, and stays up long enough to be noticed.
    Rectangle {
        id: noticeBanner
        visible: false
        z: 60
        property string bannerText: ""
        anchors {
            left: parent.left
            right: parent.right
            bottom: parent.bottom
            leftMargin: Theme.horizontalPageMargin
            rightMargin: Theme.horizontalPageMargin
            bottomMargin: Theme.itemSizeLarge
        }
        height: noticeBannerLabel.height + 2 * Theme.paddingMedium
        radius: Theme.paddingMedium
        color: Qt.rgba(0.05, 0.25, 0.12, 0.96)
        border.color: "#4caf50"
        border.width: 1
        Label {
            id: noticeBannerLabel
            anchors {
                left: parent.left
                right: parent.right
                leftMargin: Theme.paddingLarge
                rightMargin: Theme.paddingLarge
                verticalCenter: parent.verticalCenter
            }
            text: noticeBanner.bannerText
            color: Theme.primaryColor
            font.pixelSize: app.fs(Theme.fontSizeMedium)
            font.bold: true
            wrapMode: Text.Wrap
            horizontalAlignment: Text.AlignHCenter
        }
        Timer {
            id: noticeBannerTimer
            interval: 6000
            repeat: false
            onTriggered: noticeBanner.visible = false
        }
    }
    function showNoticeBanner(text, durationMs) {
        if (text === undefined || text === null || text === "")
            return
        noticeBanner.bannerText = text
        noticeBanner.visible = true
        noticeBannerTimer.interval = (durationMs && durationMs > 0) ? durationMs : 6000
        noticeBannerTimer.restart()
    }

    // Copy `text` to the system clipboard and flash a confirmation banner.
    function copyText(text) {
        if (text === undefined || text === "")
            return
        try {
            if (typeof Clipboard !== "undefined") {
                Clipboard.text = text
            }
        } catch (e) {}
        copyToast.bannerText = qsTr("Copied")
        copyToast.visible = true
        copyToastTimer.restart()
    }

    // ── Battery: adaptive polling ─────────────────────────────────────────
    // The feed is pulled from the worker by this poll. It used to run every
    // 300 ms forever, also in the background and with nothing happening. Now:
    // fast while something is going on (agent working, a reply streaming in,
    // speech, dictation, the user just acted), slower when idle, and slow in
    // the background (the worker keeps collecting; nothing is lost, it is
    // only shown later). The worker is told too, so it re-polls the server
    // less often while the app is not on screen.
    readonly property bool appActive: Qt.application.state === Qt.ApplicationActive
    onAppActiveChanged: {
        bridge.set_app_active(appActive)
        if (appActive)
            app.pokePoll()
    }
    // Set by activity (new feed lines, user actions); drops after a few quiet seconds.
    property bool pollFast: true
    Timer {
        id: pollFastHold
        interval: 4000
        onTriggered: app.pollFast = false
    }
    function pokePoll() {
        app.pollFast = true
        pollFastHold.restart()
        if (!pollTimer.running)
            pollTimer.start()
    }
    readonly property bool pollBusy: app.statusBase(app.statusText) === app.kServerStatusBusy
                                     || app.ttsPlaying || app.ttsSynth
                                     || app.recording || app.recognizing
    readonly property int pollInterval: {
        if (!app.appActive)
            return app.pollBusy ? 1000 : 2000
        return (app.pollBusy || app.pollFast) ? 300 : 900
    }
    Timer {
        id: pollTimer
        interval: app.pollInterval
        running: true
        repeat: true
        onTriggered: app.poll()
    }
    Timer {
        id: modelCatalogSettleTimer
        interval: 3000
        repeat: false
        onTriggered: app.modelsSettled = app.modelsLoaded
    }

    // TTS player. The worker (Rust) is the single source of truth for the
    // speech queue, for the "is the user dictating" decision and for
    // cancellation; QML only plays the one file it is told to play and reports
    // back when it stopped. This removes the QML↔Rust race between the two
    // state machines (a cancelled part could otherwise "ripen" and start
    // playing after the user already stopped it).
    MediaPlayer {
        id: ttsPlayer
        onPlaybackStateChanged: {
            if (ttsPlayer.playbackState !== MediaPlayer.StoppedState)
                return
            // Only report a stop we did NOT initiate ourselves. Assigning a new
            // `source` also resets the state to Stopped while `ttsPlaying` is
            // still false, so that transient must not be acked.
            var donePath = app.ttsPlaying ? app.ttsCurrentPath : ""
            app.ttsCurrentPath = ""
            app.ttsPlaying = false
            app.ttsSynth = false
            app.speakingBubble = ""
            if (donePath !== "")
                app.voiceCmd(app.cmdTtsPlayed, donePath)
        }
    }
    // Play the single file the worker handed us. The worker already decided
    // this is allowed now (not dictating, nothing else playing).
    function playTts(path, body) {
        if (path === "" || path === undefined)
            return
        // Assign the source first (it may reset the player to StoppedState);
        // only then mark the file active and start playback, so the state
        // handler above never acks a half-set file.
        ttsPlayer.source = "file://" + path
        app.ttsCurrentPath = path
        // The worker echoes the exact bubble text it synthesised, so the
        // "stop/speak" button follows the bubble actually sounding.
        app.speakingBubble = (body === "" || body === undefined) ? "" : body
        app.ttsPlaying = true
        app.ttsSynth = false
        ttsPlayer.play()
    }
    // Silence the local player without telling the worker (used when the
    // worker itself ordered the stop, or because a stop command is already on
    // its way — no point reporting a finished playback it will ignore anyway).
    function stopTtsPlayer() {
        app.ttsCurrentPath = ""
        app.ttsPlaying = false
        app.ttsSynth = false
        app.speakingBubble = ""
        ttsPlayer.stop()
    }
    // User stop (bubble button / cover): silence now and ask the worker to drop
    // its whole queue and invalidate any synthesis still running.
    function stopTts() {
        app.voiceCmd(app.cmdTtsCancel, "")
        app.stopTtsPlayer()
    }
    function speakText(text) {
        app.speakingBubble = text
        app.ttsSynth = true
        app.voiceCmd(app.cmdTts, text)
    }

    // Rebuild the feed ONLY when something actually changed: a plain
    // `app.messages = acc` swaps the array and forces the ListView to
    // destroy/recreate every delegate (markdown→HTML + rich-text layout)
    // even for the same lines, on every 300 ms poll. Returns true if the
    // model array was replaced. `mutated` is set when a limb was edited
    // in place (live [[think]] bubble) — same array, but the feed MUST
    // refresh, so we hand the view a fresh copy.
    function applyFeed(acc, mutated) {
        if (mutated) {
            app.messages = acc.slice()
            return true
        }
        var cur = app.messages
        if (cur.length === acc.length) {
            var same = true
            for (var fi = 0; fi < acc.length; fi++)
                if (cur[fi] !== acc[fi]) {
                    same = false
                    break
                }
            if (same)
                return false
        }
        app.messages = acc
        return true
    }

    function poll() {
        bridge.gui_mark("start")
        // The id before the status: the worker publishes a session's status
        // before its id, so a status read under the awaited id is its own.
        var settled = app.awaitedSession === ""
                || bridge.current_session_id() === app.awaitedSession
        if (settled)
            app.awaitedSession = ""
        var st = bridge.status_text()
        if (st !== undefined && st !== "")
            app.statusText = st
        app.compactionActive = bridge.compaction_active()
        if (!settled) {
            // Still the previous session's status: no run started or ended.
        } else if (app.statusBase(app.statusText) === "busy") {
            if (!app.wasBusy)
                app.livePartId = ""
            app.wasBusy = true
        } else if (app.wasBusy) {
            app.wasBusy = false
            // A subagent's page shows the subagent's own status.
            if (!app.showingSubsession)
                app.notifyAgentFinished()
        }
        var msgs = bridge.drain_messages()
        if (msgs !== "" && msgs !== undefined && msgs !== null)
            app.pokePoll()
        if (msgs !== "" && msgs !== undefined) {
            bridge.gui_mark("feed-parse")
            var lines = msgs.split("\u001e")
            var acc = app.messages
            var accMutated = false
            for (var i = 0; i < lines.length; i++) {
                var line = lines[i]
                if (line !== "") {
                    // Line without the timestamp — used for [[think]] and for
                    // binding auto-TTS to the bubble.
                    var bodyTmp = app.stripTs(line)

                    // Server error (e.g. "free usage exceeded") — notify right
                    // away and push a red bubble, so it does not look like the
                    // agent is silently working. Worker sends `[[e:CODE...]]`
                    // for live errors and `[[q:CODE...]]` for errors reloaded
                    // from history (quiet: red bubble only, no new alert).
                    if (app.lineIs(bodyTmp, app.kErrOpen)
                            || app.lineIs(bodyTmp, app.kQuietErrOpen)) {
                        app.recognizing = false
                        var errTag = app.lineIs(bodyTmp, app.kQuietErrOpen)
                                     ? app.kQuietErrOpen : app.kErrOpen
                        var errText = app.trSvc(errTag, bodyTmp)
                        if (errTag === app.kErrOpen)
                            app.publishError(errText)
                        acc = acc.concat(app.kTsOpen + app.msOf(line) + app.kTsClose
                                         + app.kErrTag + errText)
                        continue
                    }

                    // Service notice (voice/TTS/STT/catalog messages): worker
                    // sends `[[s:KEY\u001fARG…]]`, we translate by the app
                    // language and render as a SYSTEM bubble (no speak button,
                    // no auto-TTS binding — see isSvc in ChatPage).
                    if (app.lineIs(bodyTmp, app.kSvcOpen)) {
                        acc = acc.concat(app.kTsOpen + app.msOf(line) + app.kTsClose
                                         + app.kSvcTag + app.trSvc(app.kSvcOpen, bodyTmp))
                        continue
                    }

                    // Control line: the STT cycle finished (terminal message
                    // was sent before it). Stop the mic loader; not a bubble.
                    if (app.lineIs(bodyTmp, app.kSttDoneTag)) {
                        app.recognizing = false
                        continue
                    }

                    // Control line: the worker stopped the speech (the user
                    // pressed a stop button or started dictating). Silence the
                    // player; the worker already dropped its queue, so we must
                    // NOT report this stop back as a finished playback.
                    if (app.lineIs(bodyTmp, app.kTtsStopTag)) {
                        app.stopTtsPlayer()
                        continue
                    }

                    // Live model reasoning ([[thinklive]]): the worker streams
                    // deltas of `type:"reasoning"` parts while the model thinks.
                    // The line carries the part-id (`[[p:<id>]]`); we edit the
                    // bubble with that id IN PLACE — wherever it sits — so the text
                    // grows live instead of stacking a bubble per chunk, and a new
                    // block (think → tool → think) gets a fresh bubble (new id).
                    if (app.lineIs(bodyTmp, app.kThinkLiveTag)) {
                        if (!app.showReasoning)
                            continue
                        var rPart = app.partIdOf(bodyTmp)
                        app.livePartId = rPart
                        var rText = app.stripPartId(bodyTmp.substring(app.kThinkLiveTag.length))
                        var rLine = app.kTsOpen + app.msOf(line) + app.kTsClose
                                    + app.kThinkTag + rText
                        if (rPart !== "")
                            rLine += app.kPartIdOpen + rPart + app.kTagClose
                        var rIdx = app.liveIndexOf(acc, rPart)
                        if (rIdx >= 0) {
                            acc[rIdx] = rLine
                            accMutated = true
                        } else {
                            acc = acc.concat(rLine)
                        }
                        continue
                    }

                    // Live answer ([[answerlive]]): the worker streams deltas of
                    // every answer text part while the model types. The line carries
                    // the part-id (`[[p:<id>]]`); we edit the bubble with that id IN
                    // PLACE — wherever it sits in the feed — so the answer grows live
                    // and the text-end re-push lands in the SAME bubble even if a
                    // tool row was appended in between (the old position-based
                    // replacement duplicated the answer in that case).
                    if (app.lineIs(bodyTmp, app.kAnswerLiveTag)) {
                        var aPart = app.partIdOf(bodyTmp)
                        app.livePartId = aPart
                        var aText = app.stripPartId(bodyTmp.substring(app.kAnswerLiveTag.length))
                        var aLine = app.kTsOpen + app.msOf(line) + app.kTsClose + aText
                        if (aPart !== "")
                            aLine += app.kPartIdOpen + aPart + app.kTagClose
                        var aIdx = app.liveIndexOf(acc, aPart)
                        if (aIdx >= 0) {
                            acc[aIdx] = aLine
                            accMutated = true
                        } else {
                            acc = acc.concat(aLine)
                        }
                        continue
                    }

                    // Model reasoning ([[think]]) — Rust sends it as a line
                    // before the answer; hidden when the setting is off.
                    if (app.lineIs(bodyTmp, app.kThinkTag) && !app.showReasoning)
                        continue

                    // Terminal recognition result — drop the loader.
                    if (app.lineIs(line, app.kSttTag))
                        app.recognizing = false

                    // Recognised (STT): into the input or straight to the agent — depending on settings.
                    if (app.lineIs(line, app.kSttTag)) {
                        var text = line.substring(app.kSttTag.length).replace(/^\s+/, "")
                        if (text !== "") {
                            // Under a subagent's page the text goes to the
                            // chat's field: the shown session is read-only.
                            if ((app.inputMode === "voice" || app.sendImmediately)
                                    && !app.showingSubsession) {
                                bridge.send_prompt(text, app.deliveryNow())
                            } else {
                                app.dictated(text)
                            }
                        }
                        continue
                    }

                    // TTS synthesis done: play the file the worker handed us.
                    // Format: `[[tts]]<path>\u001f<body>` — the body is the exact
                    // answer text the file belongs to (bound to its bubble).
                    if (app.lineIs(line, app.kTtsTag)) {
                        var ttsRest = line.substring(app.kTtsTag.length).replace(/^\s+/, "")
                        var ttsSep = ttsRest.indexOf(app.kArgSep)
                        var ttsPath = ttsSep >= 0 ? ttsRest.substring(0, ttsSep) : ttsRest
                        var ttsBody = ttsSep >= 0 ? ttsRest.substring(ttsSep + 1) : ""
                        if (ttsPath !== "")
                            app.playTts(ttsPath, ttsBody)
                        continue
                    }

                    // A cancelled prompt: its text goes back into the
                    // composer, after whatever is being typed.
                    if (app.lineIs(bodyTmp, app.kRestoreDraftTag)) {
                        app.dictated(bodyTmp.substring(app.kRestoreDraftTag.length))
                        continue
                    }

                    // Control line: the session revert flag (`[[reverted]]<0|1>`).
                    // Drives the "Restore reverted messages" banner.
                    if (app.lineIs(bodyTmp, app.kRevertedTag)) {
                        app.reverted =
                            bodyTmp.substring(app.kRevertedTag.length).replace(/\s+$/, "") === "1"
                        continue
                    }

                    // Control line: drop the transcript (`[[clearfeed]]`). The
                    // worker emits it before loading a session's history, so
                    // the loaded feed starts from scratch.
                    if (app.lineIs(bodyTmp, app.kClearFeedTag)) {
                        acc = []
                        accMutated = true
                        continue
                    }

                    // Inline tool call ([[tool]]): one row per callID, replaced
                    // in place as the call moves running → completed/error
                    // (TUI-style inline tools in the transcript).
                    if (app.lineIs(bodyTmp, app.kToolTag)) {
                        // A subagent's row stays: it opens the subagent's session.
                        if (app.toolCalls === "hide"
                                && app.toolField(line, 1) !== app.kSubagentTool)
                            continue
                        var toolId = app.toolCallId(line)
                        if (toolId !== "") {
                            var tIdx = -1
                            for (var ti = 0; ti < acc.length; ti++) {
                                if (app.toolCallId(acc[ti]) === toolId) {
                                    tIdx = ti
                                    break
                                }
                            }
                            if (tIdx >= 0) {
                                // Keep the original position/timestamp; refresh
                                // only the payload (status/text).
                                acc[tIdx] = app.kTsOpen + app.msOf(acc[tIdx])
                                            + app.kTsClose + bodyTmp
                                accMutated = true
                            } else {
                                acc = acc.concat(line)
                            }
                        }
                        continue
                    }

                    acc = acc.concat(line)
                }
            }
            // Only re-push the model when it actually changed; the accMax debug
            // scan was removed (it walked the whole feed on every poll).
            app.applyFeed(acc, accMutated)
        }
        bridge.gui_mark("sessions")
        var sess = bridge.sessions_json()
        if (app.pollChanged("sessions", sess)) {
            try {
                app.sessions = JSON.parse(sess)
            } catch (e) {
                console.log("sessions parse error: " + e)
            }
        }
        bridge.gui_mark("todos")
        var t = bridge.todo_json()
        if (app.pollChanged("todos", t)) {
            try {
                app.todos = JSON.parse(t)
            } catch (e) {
                console.log("todo parse error: " + e)
            }
        }
        bridge.gui_mark("models")
        var md = bridge.models_json()
        if (app.pollChanged("models", md)) {
            try {
                app.models = JSON.parse(md)
                app.modelsLoaded = true
                app.modelsSettled = false
                modelCatalogSettleTimer.restart()
            } catch (e) {
                console.log("models parse error: " + e)
            }
        }
        bridge.gui_mark("sounds")
        if (app.sounds.length === 0) {
            var snd = bridge.sounds_json()
            if (snd !== "" && snd !== undefined) {
                try {
                    var sndList = JSON.parse(snd)
                    app.sounds = sndList
                    var chosen = false
                    for (var si = 0; si < sndList.length; si++)
                        if (sndList[si].path === app.dingSound)
                            chosen = true
                    // Migrate an old system-sound path to the bundled set.
                    if (!chosen && sndList.length > 0)
                        app.setDingSound(sndList[0].path)
                } catch (e) {
                    console.log("sounds parse error: " + e)
                }
            }
        }
        bridge.gui_mark("cid")
        var cid = bridge.current_session_id()
        if (cid !== undefined && cid !== null && cid !== app.currentSessionId) {
            app.currentSessionId = cid
            // A reconnect resumes the remembered session, the one under the
            // subagent pages: show the top page's session again.
            if (app.sessionTrail.length > 0 && cid === app.sessionTrail[0])
                bridge.open_child_session(app.sessionTrail[app.sessionTrail.length - 1])
            // A new session became active — apply the mode saved for it
            // (Build/Plan) if any; sessions without a saved choice live
            // in the server's default mode.
            if (cid !== "" && cid in app.sessionModes
                    && !(cid in app.sessionModesApplied)) {
                app.sessionModesApplied[cid] = true
                bridge.set_mode(cid, app.sessionModes[cid])
            }
        }
        bridge.gui_mark("nav")
        var nav = bridge.take_nav()
        if (nav !== undefined && nav >= 0)
            app.requestPage(nav)
        bridge.gui_mark("voice")
        var v = bridge.voice_status_json()
        if (app.pollChanged("voice", v)) {
            try {
                var vo = JSON.parse(v)
                app.voiceModels = vo.models || []
                app.chosenStt = vo.stt || ""
                app.chosenTts = vo.tts || ""
                app.ttsModelReady = app.chosenTts !== ""
                app.voiceLang = vo.lang || "auto"
                if (vo.langs && vo.langs.length) {
                    var opts = [{ id: "auto", name: qsTr("Auto (detect)") }]
                    app.voiceLangOptions = opts.concat(vo.langs)
                }
            } catch (e) {
                console.log("voice parse error: " + e)
            }
        }
        bridge.gui_mark("perms")
        var pj = bridge.permissions_json()
        if (pj !== "" && pj !== undefined) {
            try {
                var parsed = JSON.parse(pj)
                app.pendingPermissions = parsed
                // New requests (not shown yet) — signal the user.
                var fresh = false
                for (var pi = 0; pi < parsed.length; pi++) {
                    var pid = parsed[pi].id
                    if (app.knownPermissionIds.indexOf(pid) < 0) {
                        app.knownPermissionIds = app.knownPermissionIds.concat(pid)
                        fresh = true
                    }
                }
                if (fresh) {
                    app.notifyPermission()
                }
                // The card follows the list: it shows itself while the server
                // waits for an answer and hides itself when the request is
                // gone (answered or withdrawn).
                app.permissionOverlayVisible = parsed.length > 0
                // A settled request clears the reason and the error.
                if (parsed.length === 0) {
                    app.permissionReason = ""
                    app.permissionError = ""
                }
            } catch (e) {
                console.log("permissions parse error: " + e)
            }
        }
        var perr = bridge.permission_error()
        if (perr !== undefined && perr !== null)
            app.permissionError = perr
        var spj = bridge.saved_permissions_json()
        if (app.pollChanged("savedPermissions", spj)) {
            try {
                app.savedPermissions = JSON.parse(spj)
                if (app.permissionAskEach && app.savedPermissions.length > 0)
                    app.revokeSavedPermissionsForAskEach()
            } catch (e) {
                console.log("saved permissions parse error: " + e)
            }
        }
        bridge.gui_mark("inbox")
        var ij = bridge.inbox_json()
        if (app.pollChanged("inbox", ij)) {
            try {
                app.pendingInbox = JSON.parse(ij)
            } catch (e) {
                console.log("inbox parse error: " + e)
            }
        }
        bridge.gui_mark("forms")
        var fj = bridge.forms_json()
        if (fj !== "" && fj !== undefined) {
            try {
                var fparsed = JSON.parse(fj)
                app.pendingForms = fparsed
                if (fparsed.length === 0) {
                    // The server has no form waiting any more.
                    app.currentFormId = ""
                    app.formOverlayVisible = false
                } else {
                    var fid = fparsed[0].id
                    if (fid !== app.currentFormId) {
                        // A new form — build the answer state and show it.
                        app.currentFormId = fid
                        app.initFormAnswers(fparsed[0])
                        app.formFieldsCache = app.formFieldList(fparsed[0])
                        app.notifyForm()
                        app.formOverlayVisible = true
                    }
                }
            } catch (e) {
                console.log("forms parse error: " + e)
            }
        }
        bridge.gui_mark("settings")
        var sj = bridge.settings_json()
        if (app.pollChanged("settings", sj)) {
            try {
                var sjson = JSON.parse(sj)
                if (sjson.workdir !== undefined && sjson.workdir !== "")
                    app.workdir = sjson.workdir
            } catch (e) {
                console.log("settings parse error: " + e)
            }
        }
        bridge.gui_mark("auth")
        var connected = bridge.provider_key_set()
        if (connected !== app.opencodeConnected)
            app.opencodeConnected = connected
        bridge.gui_mark("login")
        var lj = bridge.console_login_json()
        if (app.pollChanged("login", lj)) {
            try {
                var lo = JSON.parse(lj)
                var prevLoginState = app.consoleLogin ? app.consoleLogin.state : "idle"
                app.consoleLogin = lo
                // Open the verification page automatically, exactly once per URL.
                if (lo.state === "waiting" && lo.url !== ""
                        && lo.url !== app.consoleLoginOpenedUrl) {
                    app.consoleLoginOpenedUrl = lo.url
                    Qt.openUrlExternally(lo.url)
                }
                if (lo.state !== "waiting")
                    app.consoleLoginOpenedUrl = ""
                // Verification finished in the browser: show a prominent
                // in-app banner + system notification, not only a small line
                // in Settings or a chat bubble that may be off-screen.
                if (lo.state === "success" && prevLoginState !== "success") {
                    var verifiedText = qsTr("Account verification complete — signed in to OpenCode")
                    if (Qt.application.state === Qt.ApplicationActive)
                        app.playDing()
                    app.publishNotification(qsTr("opencode"), verifiedText)
                    app.showNoticeBanner(verifiedText, 6000)
                }
            } catch (e) {
                console.log("console login parse error: " + e)
            }
        }
        bridge.gui_mark("end")
    }

    function statusColor(s) {
        if (s.indexOf(app.kServerStatusRetryPrefix) === 0) return "#ff9800"
        switch (s) {
        case app.kServerStatusConnecting: return "#2196f3"
        case app.kServerStatusIdle:       return "#4caf50"
        case app.kServerStatusBusy:       return "#ffc107"
        case app.kServerStatusError:      return "#f44336"
        default:                          return Theme.secondaryColor
        }
    }

    // Display text of a server status (the worker sends fixed keys).
    function statusLabel(s) {
        switch (s) {
        case app.kServerStatusConnecting: return qsTr("connecting")
        case app.kServerStatusIdle:       return qsTr("idle")
        case app.kServerStatusBusy:       return qsTr("busy")
        case app.kServerStatusError:      return qsTr("error")
        default:
            console.warn("statusLabel: unknown server status '" + s + "' shown as-is")
            return s
        }
    }



    // Base status independent of the retry detail token (`retry|…` counts as
    // busy). The worker sets `retry|<next_ms>|<attempt>|<message>` while the
    // server is retrying a failed model call (see worker.rs `session.status`).
    function statusBase(s) {
        return s.indexOf(app.kServerStatusRetryPrefix) === 0 ? app.kServerStatusBusy : s
    }

    // Human-readable remaining time: "23h 12m", "4m 05s", "45s".
    function formatRemainingTime(seconds) {
        if (seconds <= 0) return ""
        if (seconds >= 3600) {
            var h = Math.floor(seconds / 3600)
            var m = Math.floor((seconds % 3600) / 60)
            return h + "h " + (m < 10 ? "0" : "") + m + "m"
        }
        if (seconds >= 60) {
            var mins = Math.floor(seconds / 60)
            var secs = seconds % 60
            return mins + "m " + (secs < 10 ? "0" : "") + secs + "s"
        }
        return seconds + "s"
    }

    // ── Attachments ──────────────────────────────────────────────────────
    // Files picked for the next prompt: [{path, name, kind}], kind = image|pdf.
    property var attachments: []
    // What the current model reads; the attach button shows only when it
    // reads images or PDFs.
    property var currentInputs: (currentModelInfo && currentModelInfo.inputs)
                                ? currentModelInfo.inputs : []
    readonly property bool canAttachImages: currentInputs.indexOf(kInputImage) >= 0
    readonly property bool canAttachPdf: currentInputs.indexOf(kInputPdf) >= 0
    readonly property bool canAttachVideo: currentInputs.indexOf(kInputVideo) >= 0
    readonly property bool canAttach: canAttachImages || canAttachPdf

    function attachmentKind(path) {
        var p = ("" + path).toLowerCase()
        var ext = p.substring(p.lastIndexOf(".") + 1)
        if (["png", "jpg", "jpeg", "gif", "webp", "bmp"].indexOf(ext) >= 0)
            return app.kInputImage
        if (ext === "pdf")
            return app.kInputPdf
        if (["mp4", "mov", "3gp", "mkv", "webm"].indexOf(ext) >= 0)
            return app.kInputVideo
        return ""
    }
    function attachmentSupported(a) {
        return a.kind !== "" && app.currentInputs.indexOf(a.kind) >= 0
    }
    function addAttachment(path) {
        var p = "" + path
        if (p.indexOf("file://") === 0)
            p = decodeURIComponent(p.substring("file://".length))
        if (p === "")
            return
        for (var i = 0; i < app.attachments.length; i++)
            if (app.attachments[i].path === p)
                return
        app.attachments = app.attachments.concat([{
            path: p, name: p.substring(p.lastIndexOf("/") + 1), kind: app.attachmentKind(p) }])
    }
    function removeAttachment(index) {
        var a = app.attachments.slice()
        a.splice(index, 1)
        app.attachments = a
    }

    // The delivery a send uses now: the setting while the agent works, the
    // server default ("") otherwise, where steer and queue behave the same.
    function deliveryNow() {
        return (app.pollBusy && app.sendWhileBusy) ? app.busyDelivery : ""
    }

    // `delivery`: steer, queue, or empty for the server default.
    function send(text, delivery) {
        app.pokePoll()
        var t = ("" + text).trim()
        // Only files the current model can read are sent; the chips of the
        // others say so before sending.
        var files = app.attachments.filter(app.attachmentSupported)
        if (t === "" && files.length === 0)
            return
        // A new prompt clears the revert server-side (the reverted tail is
        // dropped on the next turn), so the banner goes away too.
        app.reverted = false
        // No bubble here: the prompt shows as pending (pendingInbox) and
        // enters the chat when the server delivers it.
        if (files.length > 0)
            bridge.send_prompt_files(t, JSON.stringify(files.map(function(f) { return f.path })), delivery || "")
        else
            bridge.send_prompt(t, delivery || "")
        app.attachments = []
    }

    // Session mode (build/plan agent) — a property of a particular session. The
    // choice is remembered per session in sessionModes and applied when it is
    // opened (in poll()) or immediately if the session is active.
    function sessionMode(sid) {
        if (sid && sid in app.sessionModes && app.sessionModes[sid])
            return app.sessionModes[sid]
        return "build"
    }
    function setSessionMode(sid, mode) {
        if (!sid || (mode !== "build" && mode !== "plan"))
            return
        app.sessionModes[sid] = mode
        sessionModesSetting.value = JSON.stringify(app.sessionModes)
        sessionModesSetting.sync()
        if (sid === app.currentSessionId) {
            app.sessionModesApplied[sid] = true
            bridge.set_mode(sid, mode)
        }
    }

    function clearHistory() { app.messages = [] }

    // --- Voice module -----------------------------------------------------
    function voiceCmd(cmd, val) {
        bridge.voice_command(cmd, val === undefined ? "" : val)
    }
    // Strong haptic tick for PTT press/release, via NGF (NonGraphicalFeedback).
    // This is the same mechanism the system keyboard uses and it reaches the
    // vibrator directly; ThemeEffect's PressWeak stayed silent on this device.
    function pttHaptic() {
        if (!app.pttVibrate)
            return
        try {
            pttFeedback.play()
        } catch (e) {
            // Haptics are cosmetic — never let them break PTT.
        }
    }
    function startPttHold() {
        if (!app.recording) {
            // The mic and the speaker must never fight: silence playback now
            // (locally, for instant feedback) and let the worker drop its own
            // queue — VoiceRecordStart makes Rust stop all speech and
            // invalidate anything still synthesising.
            app.stopTtsPlayer()
            app.recognizing = false
            app.recording = true
            app.voiceCmd(app.cmdRecordStart, "")
            app.pttHaptic()
        }
    }
    function stopPttHold() {
        dictationTimer.stop()
        if (app.recording) {
            // recognizing FIRST, then recording=false: the worker only resumes
            // speech after recognition finishes, so playback cannot start in
            // the gap before STT begins.
            app.recognizing = true
            app.recording = false
            app.voiceCmd(app.cmdRecordStop, "")
            app.pttHaptic()
        }
    }

    // ── Cover quick actions (обложка) ──────────────────────────────────
    // Ask the chat page to focus the prompt input (the keyboard opens on focus).
    signal quickComposeRequested()
    // Mic dictation from the cover: open the chat page, start recording and
    // let the user speak; after the timeout the dictation stops by itself
    // (then, in voice/PTT modes, the prompt goes out / into the input).
    function startQuickDictation() {
        if (app.recording)
            return
        app.requestPage(2)
        app.startPttHold()
        dictationTimer.restart()
    }
    Timer {
        id: dictationTimer
        interval: 12000
        repeat: false
        onTriggered: app.stopPttHold()
    }
    function voiceModelsFor(engine) {
        var out = []
        for (var i = 0; i < app.voiceModels.length; i++)
            if (app.voiceModels[i].engine === engine)
                out.push(app.voiceModels[i])
        return out
    }
    function modelName(id, list) {
        for (var i = 0; i < list.length; i++)
            if (list[i].model_id === id)
                return list[i].name
        return "—"
    }
    function sttModelName() {
        return app.modelName(app.chosenStt, app.voiceModelsFor(app.engineStt))
    }
    function ttsModelName() {
        return app.modelName(app.chosenTts, app.voiceModelsFor(app.engineTts))
    }
    function humanSize(b) {
        if (!b) return ""
        var g = b / (1024*1024*1024)
        if (g >= 1) return g.toFixed(1) + " GB"
        var m = b / (1024*1024)
        if (m >= 1) return Math.round(m) + " MB"
        return Math.round(b / 1024) + " KB"
    }

    function newSession(title) {
        app.messages = []
        bridge.new_session(title ? title : "")
        app.requestPage(2)
    }

    // Ask for a session name before creating one. Skipping the dialog (or
    // accepting with an empty field) creates the session with a server-generated
    // title, exactly like before.
    function openNewSessionDialog() {
        if (app.pageStack && app.pageStack.currentPage !== null)
            app.pageStack.push(sessionNameDialog, { mode: "new" })
        else
            newSession()
    }

    // Rename an existing session (same dialog, "rename" mode).
    function openRenameSessionDialog(id, title) {
        if (app.pageStack && app.pageStack.currentPage !== null)
            app.pageStack.push(sessionNameDialog, {
                mode: "rename",
                sessionId: id,
                currentTitle: title
            })
        else
            renameSession(id, title)
    }

    function openSession(id) {
        app.messages = []
        bridge.open_session(id)
        app.requestPage(2)
    }

    // The sessions shown while subagent pages are pushed: the chat's session
    // first, then one per page, the top page's last. Empty without pages.
    property var sessionTrail: []
    readonly property bool showingSubsession: sessionTrail.length > 0
    // Per pushed page, the feed below it: `{ model, lines }`, the top page's
    // last. The model keeps showing those lines while the page is up.
    property var feedTrail: []

    // Push a subagent's session (tapped on its parent's tool row) as a
    // read-only page. It is shown without being remembered for resume.
    function openSubsession(id, title) {
        var trail = app.sessionTrail
        // A second tap while the page slides in; a push then may be refused.
        if (id === "" || pageStack.busy || (trail.length > 0 && trail[trail.length - 1] === id))
            return
        var page = pageStack.push(Qt.resolvedUrl("pages/SubSessionPage.qml"),
                                  { appWindow: app, sessionId: id, title: title !== "" ? title : id })
        if (!page)
            return
        // The worker names a session before its rows show, so a fresh read
        // names the chat the tapped row is in; the polled copy may lag.
        app.sessionTrail = (trail.length > 0 ? trail : [bridge.current_session_id()]).concat([id])
        app.feedTrail = app.feedTrail.concat([{ model: app.feedTarget, lines: app.messages }])
        app.feedTarget = page.feed
        app.messages = []
        // The status shown becomes the subagent's: its change is no finish.
        app.wasBusy = false
        app.awaitedSession = id
        bridge.open_child_session(id)
    }

    // The page showing subagent session `id` was popped: show the session it
    // was pushed from. Only the chat's own session is remembered for resume.
    function closeSubsession(id) {
        var trail = app.sessionTrail
        if (trail.length < 2 || trail[trail.length - 1] !== id)
            return
        var back = trail[trail.length - 2]
        app.sessionTrail = trail.length === 2 ? [] : trail.slice(0, trail.length - 1)
        // The page below still shows its lines: the reload replaces them in
        // one go (the worker sends the clear with the history), changing only
        // what changed since.
        var below = app.feedTrail[app.feedTrail.length - 1]
        app.feedTrail = app.feedTrail.slice(0, app.feedTrail.length - 1)
        app.feedTarget = below.model
        app.messages = below.lines
        app.wasBusy = false
        app.awaitedSession = back
        if (app.sessionTrail.length === 0)
            bridge.open_session(back)
        else
            bridge.open_child_session(back)
    }

    function openSessionSettings(id) {
        app.messages = []
        bridge.open_session(id)
        app.requestPage(3)
    }

    function renameSession(id, title) {
        bridge.rename_session(id, title)
    }

    function deleteSession(id) {
        bridge.delete_session(id)
    }

    function deleteAllSessions() {
        // Empty new session: reset the feed, otherwise the old history would
        // remain after delete_all (Rust creates the new session asynchronously).
        app.messages = []
        app.currentSessionId = ""
        bridge.delete_all_sessions()
        app.requestPage(2)
    }

    function forkSession(id) {
        app.messages = []
        app.currentSessionId = ""
        bridge.fork_session(id)
    }

    // Fork the current session at a message (long-press menu on a user bubble).
    function forkFrom(msgId) {
        var sid = app.currentSessionId
        if (!msgId || sid === "")
            return
        app.messages = []
        app.currentSessionId = ""
        app.reverted = false
        bridge.fork_from(sid, msgId)
    }

    // Revert the current session tail starting at a user message.
    function revertTo(msgId) {
        var sid = app.currentSessionId
        if (!msgId || sid === "")
            return
        app.messages = []
        bridge.revert_to(sid, msgId)
    }

    // Restore the reverted tail (banner button).
    function unrevertSession() {
        var sid = app.currentSessionId
        if (sid === "")
            return
        app.messages = []
        bridge.unrevert_session(sid)
    }

    function summarizeSession(id) {
        // Compaction streams its summary as a normal assistant bubble now (the
        // worker runs the blocking POST off-task so SSE keeps flowing), and
        // `session.compacted` reloads the feed at the end. Switch to the chat so
        // the live "Compacting…" notice and the growing summary are visible.
        bridge.summarize_session(id)
        app.requestPage(2)
    }
    function abortSession(id) { bridge.abort_session(id) }
    function cancelPending(id) { bridge.cancel_pending(app.currentSessionId, id) }
    function setPendingDelivery(id, delivery) { bridge.set_pending_delivery(app.currentSessionId, id, delivery) }
    function retryPending(id) { bridge.retry_pending(id) }
    function editPending(id) { bridge.edit_pending(id) }
    // Deliver a paused prompt now. A queued one is switched to steer, which
    // wakes the session; a paused steer needs the wake itself (switching it
    // to steer again would be refused as no change).
    function sendPendingNow(p) {
        if (p.delivery === app.kDeliveryQueue)
            app.setPendingDelivery(p.id, app.kDeliverySteer)
        else
            app.resumeSession()
    }
    function resumeSession() {
        if (app.currentSessionId !== "")
            bridge.resume_session(app.currentSessionId)
    }
    // `variant` (optional): reasoning preset to keep/apply; "" or omitted =
    // the server default (the server resets the variant when none is sent).
    function setModel(id, provider, model, variant) {
        app.pokePoll()
        bridge.set_model_variant(id, provider, model, variant ? variant : "")
    }

    // Session `model.variant` value meaning "no preset chosen" (mirrors the
    // server's Model.Ref default).
    readonly property string kVariantDefault: "default"

    // Catalog entry {providerID, providerName, modelID, modelName, variants}
    // of a model, or null when the catalog does not list it.
    function modelInfo(provider, model) {
        var list = app.models || []
        for (var i = 0; i < list.length; i++) {
            if (list[i].providerID === provider && list[i].modelID === model)
                return list[i]
        }
        return null
    }

    // Brand spellings a plain capitalisation gets wrong.
    readonly property var kProviderTitles: ({ "opencode": "OpenCode",
                                              "opencode-go": "OpenCode Go",
                                              "openai": "OpenAI",
                                              "xai": "xAI", "deepseek": "DeepSeek",
                                              "openrouter": "OpenRouter",
                                              "github-copilot": "GitHub Copilot" })
    // Display name of a provider id ("anthropic" → "Anthropic",
    // "google-vertex" → "Google Vertex").
    function providerTitle(pid) {
        if (!pid)
            return ""
        if (pid in app.kProviderTitles)
            return app.kProviderTitles[pid]
        var words = pid.split("-")
        for (var i = 0; i < words.length; i++)
            words[i] = words[i].charAt(0).toUpperCase() + words[i].substring(1)
        return words.join(" ")
    }

    // Human label of a reasoning variant id (ids come from the server's
    // Model.Info.variants; unknown ids are shown as-is).
    function variantLabel(v) {
        if (!v || v === app.kVariantDefault) return qsTr("Default")
        switch (v) {
        case "none":    return qsTr("Off")
        case "minimal": return qsTr("Minimal")
        case "low":     return qsTr("Low")
        case "medium":  return qsTr("Medium")
        case "high":    return qsTr("High")
        case "xhigh":   return qsTr("Extra high")
        case "max":     return qsTr("Max")
        }
        return v
    }

    // ── Current session's model (shared by the chat bar and session settings) ──
    property var currentSession: {
        var id = app.currentSessionId
        var list = app.sessions || []
        for (var i = 0; i < list.length; i++) {
            if (list[i].id === id)
                return list[i]
        }
        return null
    }
    // Read `app.models` directly in the binding so the entry refreshes whenever
    // the catalog is replaced (and the warning can clear on its own).
    property var currentModelInfo: {
        if (!currentSession || !currentSession.modelID)
            return null
        var list = app.models || []
        for (var i = 0; i < list.length; i++) {
            if (list[i].providerID === currentSession.providerID
                    && list[i].modelID === currentSession.modelID)
                return list[i]
        }
        return null
    }
    // "Claude Haiku 5.5 · Anthropic".
    property string currentModelText: {
        if (!currentSession || !currentSession.modelID)
            return qsTr("No model selected")
        var name = currentModelInfo ? currentModelInfo.modelName : currentSession.modelID
        return name + " · " + app.providerTitle(currentSession.providerID)
    }
    // The session's selected model is unusable when the settled model catalog
    // no longer lists it (e.g. the provider account is not signed in / has no
    // such model) or when its provider is locked (missing/rejected API key).
    // `modelsSettled` hides transient generic-catalog snapshots during startup
    // and login; `currentModelInfo` depends directly on `app.models`, so the
    // warning clears as soon as the account catalog arrives.
    readonly property bool currentModelUnavailable: {
        if (!app.modelsLoaded || !app.modelsSettled
                || !currentSession || !currentSession.modelID)
            return false
        var info = currentModelInfo
        return !info || info.locked === true
    }
    readonly property string currentModelWarningText: {
        if (!currentSession || !currentSession.modelID)
            return ""
        var info = currentModelInfo
        var name = info ? info.modelName : currentSession.modelID
        var provider = app.providerTitle(currentSession.providerID)
        if (!provider)
            provider = currentSession.providerID
        return qsTr("%1 is unavailable. You may need to sign in with the %2 account that offers it or add its API key in Settings — or choose another model.")
               .arg(name).arg(provider)
    }
    property var currentVariants: (currentModelInfo && currentModelInfo.variants)
                                  ? currentModelInfo.variants : []
    property string currentVariant: (currentSession && currentSession.variant)
                                    ? currentSession.variant : app.kVariantDefault
    // Reasoning choices: the server default first, then the model's own.
    property var variantChoices: [app.kVariantDefault].concat(currentVariants)

    // Apply a reasoning level to the current session.
    function setCurrentVariant(v) {
        var s = app.currentSession
        if (!s || !s.modelID)
            return
        app.setModel(s.id, s.providerID, s.modelID, v === app.kVariantDefault ? "" : v)
    }

    // Open the model picker for the current session.
    function openModelPicker() {
        var s = app.currentSession
        var sid = app.currentSessionId
        if (s)
            sid = s.id
        pageStack.push(Qt.resolvedUrl("pages/ModelPickerPage.qml"), {
            appWindow: app,
            sessionId: sid,
            currentProvider: s ? s.providerID : "",
            currentModel: s ? s.modelID : "",
            currentVariant: app.currentVariant
        })
    }

    // Carousel pane of the session settings (see PagedView below).
    readonly property int kPageSessionSettings: 3

    // The model button in the chat header: go to the session settings pane
    // and open its "Switch model" page there, so Back lands on the settings.
    function openModelPickerFromHeader() {
        app.requestPage(app.kPageSessionSettings)
        app.openModelPicker()
    }

    // Jump to the API-key field of `provider` in Settings (locked models).
    signal providerKeyRequested(string provider)
    function openProviderKeySettings(provider) {
        if (pageStack.depth > 1)
            pageStack.pop()
        app.requestPage(0)
        app.providerKeyRequested(provider)
    }

    // Last raw JSON seen per poll channel. The bridge returns the same string
    // on every 300 ms poll; re-parsing and re-assigning it rebuilt every view
    // bound to the list (sessions, pickers, settings) three times a second and
    // made the chat scroll stutter. Only a changed payload is applied now.
    property var lastPollJson: ({})
    function pollChanged(channel, s) {
        if (s === "" || s === undefined || s === null)
            return false
        if (app.lastPollJson[channel] === s)
            return false
        app.lastPollJson[channel] = s
        return true
    }

    // The `bridge` object is a dynamic property of this root window, visible only
    // as a bare identifier in THIS file. Pages must go through these wrappers.
    function setWorkdir(path) { bridge.set_workdir(path) }
    function authUrl() { return bridge.auth_url() }
    function providerKeySet() { return bridge.provider_key_set() }
    function saveProviderKey(key) { bridge.save_provider_key(key) }
    function providerKeySetFor(provider) { return bridge.provider_key_set_for(provider) }
    function providerKeyRejectedFor(provider) { return bridge.provider_key_rejected(provider) }
    function saveProviderKeyFor(provider, key) { bridge.save_provider_key_for(provider, key) }
    function anthropicKeysUrl() { return bridge.anthropic_keys_url() }
    function startConsoleLogin() { bridge.start_console_login() }
    function cancelConsoleLogin() { bridge.cancel_console_login() }

    function setShowReasoning(v) {
        app.showReasoning = !!v
        showReasoningSetting.value = app.showReasoning
        showReasoningSetting.sync()
    }

    onInputModeChanged: { inputModeSetting.value = app.inputMode; inputModeSetting.sync() }
    onToolCallsChanged: { toolCallsSetting.value = app.toolCalls; toolCallsSetting.sync() }
    onPttPositionChanged: { pttPositionSetting.value = app.pttPosition; pttPositionSetting.sync() }
    onTtsModeChanged: {
        ttsModeSetting.value = app.ttsMode; ttsModeSetting.sync()
        // Sync the mode with the Rust side (tts_mode), otherwise auto-TTS will not turn on.
        app.voiceCmd(app.cmdTtsMode, app.ttsMode)
    }
    onSoundOnFinishChanged: { soundOnFinishSetting.value = app.soundOnFinish; soundOnFinishSetting.sync() }
    onSoundOnPermissionChanged: { soundOnPermissionSetting.value = app.soundOnPermission; soundOnPermissionSetting.sync() }
    onSendImmediatelyChanged: { sendImmediatelySetting.value = app.sendImmediately; sendImmediatelySetting.sync() }
    onSendWhileBusyChanged: { sendWhileBusySetting.value = app.sendWhileBusy; sendWhileBusySetting.sync() }
    onBusyDeliveryChanged: { busyDeliverySetting.value = app.busyDelivery; busyDeliverySetting.sync() }
    onShowReasoningChanged: { showReasoningSetting.value = app.showReasoning; showReasoningSetting.sync() }
    onPttVibrateChanged: { pttVibrateSetting.value = app.pttVibrate; pttVibrateSetting.sync() }
    onDingSoundChanged: { if (app.dingSound) dingSetting.value = app.dingSound; dingSetting.sync() }

    // At startup we sync the saved TTS mode (auto/button/off)
    // with the Rust side — otherwise `onTtsModeChanged` will not fire for the initial value.
    Component.onCompleted: {
        // Pull the persisted settings (workdir) once at start: the worker
        // republishes them only when a settings command runs, so without this
        // the UI would keep the QML defaults even though the saved value differs
        // (visually "the setting does not survive a restart"). poll() reads
        // settings_json() and applies it to app.workdir.
        bridge.get_settings()
        app.refreshGlobalPermissionPolicy()
        app.voiceCmd(app.cmdTtsMode, app.ttsMode)
    }

    function playDing() {
        var slots = [ding1, ding2, ding3, ding4]
        var slot = null
        for (var i = 0; i < slots.length; i++) {
            var s = slots[(app.dingSlot + i) % slots.length]
            if (!s.playing) {
                slot = s
                app.dingSlot = (app.dingSlot + i + 1) % slots.length
                break
            }
        }
        if (!slot) {
            slot = slots[app.dingSlot]
            slot.stop()
            app.dingSlot = (app.dingSlot + 1) % slots.length
        }
        slot.source = app.dingSound
        slot.play()
    }

    function stopDing() {
        var slots = [ding1, ding2, ding3, ding4]
        for (var i = 0; i < slots.length; i++)
            slots[i].stop()
    }

    function setDingSound(path) {
        app.dingSound = path
        dingSetting.value = path
        dingSetting.sync()
    }

    // Dedicated preview player for the settings sound picker. MediaPlayer
    // handles loading a freshly selected WAV and reliably plays on every tap
    // (unlike reusing the short SoundEffect slots, which sometimes missed a
    // selection while the source was being swapped).
    MediaPlayer {
        id: soundPreview
        autoPlay: false
    }
    function previewDing(path) {
        if (!path)
            return
        app.setDingSound(path)
        app.stopDing()
        soundPreview.stop()
        soundPreview.source = path
        soundPreview.play()
    }

    function dingSoundName() {
        for (var i = 0; i < app.sounds.length; i++)
            if (app.sounds[i].path === app.dingSound)
                return app.sounds[i].name
        return app.dingSound
    }

    function publishNotification(summary, body) {
        notify.summary = summary
        notify.body = body
        notify.previewSummary = summary
        notify.previewBody = body
        notify.sound = app.dingSound
        notify.publish()
    }

    // Server error: always-visible notification + red bubble in the feed.
    // Does NOT alter daemon connection status (statusText reflects background daemon health).
    function publishError(msg) {
        if (msg === "") msg = qsTr("Server error")
        app.playDing()
        app.publishNotification(qsTr("Server error"), msg)
    }

    // Dev (debug build only): generate a mock server error into the feed.
    function mockServerError(kind) {
        if (app.devTools)
            bridge.mock_error(kind)
    }

    // Dev (only in a debug build): generate a mock agent access request.
    function mockPermission() {
        if (app.devTools)
            bridge.mock_permission()
    }

    function notifyAgentFinished() {
        if (!app.soundOnFinish)
            return
        if (Qt.application.state === Qt.ApplicationActive) {
            app.playDing()
        } else {
            app.publishNotification(qsTr("opencode"), qsTr("Agent finished"))
        }
    }

    function notifyPermission() {
        if (!app.soundOnPermission)
            return
        if (Qt.application.state === Qt.ApplicationActive) {
            app.playDing()
        } else {
            app.publishNotification(qsTr("opencode"), qsTr("Agent requests permission"))
        }
    }

    function notifyForm() {
        if (!app.soundOnFinish)
            return
        if (Qt.application.state === Qt.ApplicationActive) {
            app.playDing()
        } else {
            app.publishNotification(qsTr("opencode"), qsTr("Model asks a question"))
        }
    }
    function stopAgent() {
        if (app.currentSessionId !== "")
            app.abortSession(app.currentSessionId)
    }

    // Answer to an agent permission request: once / always / reject.
    // The card is NOT hidden here: it disappears when the worker confirms the
    // answer (the request leaves the queue). If the answer fails, the card
    // stays and shows the error — so the request can be answered again.
    function answerPermission(session, id, response) {
        if (response === app.replyAlways && app.permissionAskEach)
            response = app.replyOnce
        bridge.answer_permission(session, id, response, app.permissionReason)
        app.permissionReason = ""
    }

    // Revoke a saved ("always allow") rule.
    function removeSavedPermission(id) {
        bridge.remove_saved_permission(id)
    }

    // The request to show: the one of the session the user is looking at
    // first, the others wait their turn.
    readonly property var currentPermission: {
        var list = app.pendingPermissions
        if (!list || list.length === 0)
            return null
        var cid = app.currentSessionId
        for (var i = 0; i < list.length; i++) {
            if (cid !== "" && list[i].sessionID === cid)
                return list[i]
        }
        return list[0]
    }

    // show/hide the permission request overlay.
    property bool permissionOverlayVisible: false
    function showPermissionOverlay() {
        app.permissionOverlayVisible = app.pendingPermissions.length > 0
    }

    // ── Model forms (opencode v2) ───────────────────────────────────────────
    // The fields to show: the hidden ones are skipped (they are answered with
    // their default). The `when` conditions are checked while rendering.
    function formFieldList(req) {
        var out = []
        var fields = req && req.fields ? req.fields : []
        for (var i = 0; i < fields.length; i++) {
            if (fields[i].hidden === true)
                continue
            out.push(fields[i])
        }
        return out
    }
    // The field the `when` conditions refer to.
    function fieldByKey(key) {
        var fields = app.pendingForms.length > 0 && app.pendingForms[0].fields
                        ? app.pendingForms[0].fields : []
        for (var i = 0; i < fields.length; i++) {
            if (fields[i].key === key)
                return fields[i]
        }
        return undefined
    }
    // Is the field visible? All the `when` conditions must hold; a field whose
    // condition refers to an unanswered field stays hidden (as the server does).
    function fieldActive(field) {
        if (!field || !field.when || field.when.length === 0)
            return true
        for (var i = 0; i < field.when.length; i++) {
            var c = field.when[i]
            var ref = app.fieldByKey(c.key)
            var cur = ref ? app.effectiveAnswer(ref) : undefined
            if (cur === undefined)
                return false
            var eq = cur instanceof Array ? cur.indexOf(c.value) >= 0 : cur === c.value
            if (c.op === "eq" ? !eq : eq)
                return false
        }
        return true
    }
    // The options of a field: a boolean is a Yes/No choice, the others carry
    // their own options.
    function fieldOptions(field) {
        if (!field)
            return []
        if (field.type === "boolean")
            return [{ value: true, label: qsTr("Yes") }, { value: false, label: qsTr("No") }]
        if (field.options && field.options.length > 0)
            return field.options
        return []
    }
    // Does the field offer a list of options?
    function fieldHasOptions(field) {
        return field.type === "string" || field.type === "multiselect"
    }
    // Is the external step confirmed?
    function fieldAcknowledged(field) {
        return app.formAnswers[field.key] === true
    }
    // Fresh answer state for a form: the defaults of the fields (the hidden
    // ones included) and nothing else.
    function initFormAnswers(req) {
        var answers = {}
        var custom = {}
        var fields = req && req.fields ? req.fields : []
        for (var i = 0; i < fields.length; i++) {
            var f = fields[i]
            if (f.type === "external" || f.default === undefined)
                continue
            if (f.type === "multiselect" && f.default instanceof Array) {
                answers[f.key] = f.default.slice(0)
            } else if (f.type === "string" && f.options && f.options.length > 0
                       && typeof f.default === "string") {
                var known = false
                for (var j = 0; j < f.options.length; j++) {
                    if (f.options[j].value === f.default) {
                        known = true
                        break
                    }
                }
                if (known) {
                    answers[f.key] = f.default
                } else {
                    // A default that is not one of the options is an own answer.
                    custom[f.key] = f.default
                }
            } else {
                answers[f.key] = f.default
            }
        }
        app.formAnswers = answers
        app.formCustom = custom
        app.formError = ""
    }
    // The answer of a field as the server wants it (undefined = not answered).
    function effectiveAnswer(field) {
        if (!field)
            return undefined
        var a = app.formAnswers[field.key]
        var c = app.formCustom[field.key]
        if (field.type === "multiselect") {
            var arr = a instanceof Array ? a.slice(0) : []
            if (c !== undefined && c !== "" && arr.indexOf(c) < 0)
                arr.push(c)
            return arr.length > 0 ? arr : undefined
        }
        if (field.type === "string" && field.options && field.options.length > 0) {
            // The own answer wins over the picked option.
            if (c !== undefined && c !== "")
                return c
            return a === undefined ? undefined : a
        }
        if (field.type === "number" || field.type === "integer") {
            if (a === undefined || a === null || a === "")
                return undefined
            var n = Number(a)
            return isNaN(n) ? "" + a : n
        }
        return a
    }
    // Toggle an option of a field (a multiselect keeps several values).
    function toggleOption(field, value) {
        var answers = app.formAnswers
        var copy = {}
        for (var k in answers)
            copy[k] = answers[k]
        if (field.type === "multiselect") {
            var arr = answers[field.key] instanceof Array ? answers[field.key].slice(0) : []
            var idx = arr.indexOf(value)
            if (idx >= 0)
                arr.splice(idx, 1)
            else
                arr.push(value)
            copy[field.key] = arr
        } else {
            copy[field.key] = value
        }
        app.formAnswers = copy
        app.formError = ""
    }
    function isOptionSelected(field, value) {
        var a = app.formAnswers[field.key]
        if (field.type === "multiselect")
            return a instanceof Array && a.indexOf(value) >= 0
        return a === value
    }
    // The typed value of a text/number field.
    function setFieldText(field, text) {
        var answers = app.formAnswers
        var copy = {}
        for (var k in answers)
            copy[k] = answers[k]
        copy[field.key] = text
        app.formAnswers = copy
    }
    // The own answer typed by the user.
    function setFieldCustom(field, text) {
        var custom = app.formCustom
        var copy = {}
        for (var k in custom)
            copy[k] = custom[k]
        copy[field.key] = text
        app.formCustom = copy
    }
    function fieldTextValue(field) {
        var a = app.formAnswers[field.key]
        if (a === undefined || a === null)
            return ""
        return "" + a
    }
    function fieldCustomValue(field) {
        var c = app.formCustom[field.key]
        return c === undefined ? "" : c
    }
    // Open the link of an external step (the user confirms it separately).
    function openFieldUrl(field) {
        if (!field.url || field.url === "")
            return
        Qt.openUrlExternally(field.url)
    }
    // Confirm (or unconfirm) an external step.
    function acknowledgeField(field) {
        var answers = app.formAnswers
        var copy = {}
        for (var k in answers)
            copy[k] = answers[k]
        copy[field.key] = answers[field.key] === true ? false : true
        app.formAnswers = copy
        app.formError = ""
    }
    // Validate one field; returns an error message or an empty string.
    function fieldError(field, value) {
        if (field.type === "external")
            return value === true ? "" : qsTr("Confirm the opened link to continue")
        if (value === undefined)
            return field.required === true ? qsTr("Answer required") : ""
        if (field.required === true
                && (value === "" || (value instanceof Array && value.length === 0)))
            return field.type === "multiselect"
                    ? qsTr("Select at least one option") : qsTr("Answer required")
        if (field.type === "string") {
            if (typeof value !== "string")
                return qsTr("Expected text")
            if (field.minLength !== undefined && value.length < field.minLength)
                return qsTr("Must be at least %1 characters").arg(field.minLength)
            if (field.maxLength !== undefined && value.length > field.maxLength)
                return qsTr("Must be at most %1 characters").arg(field.maxLength)
            if (field.pattern !== undefined && field.pattern !== "") {
                var re = null
                try {
                    re = new RegExp(field.pattern)
                } catch (e) {
                    re = null
                }
                if (re !== null && !re.test(value))
                    return qsTr("Invalid format")
            }
            if (field.format === "email"
                    && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(value))
                return qsTr("Expected an email address")
            if (field.format === "uri" && !app.isUrl(value))
                return qsTr("Expected a URL")
            if (field.format === "date" && !app.isDate(value))
                return qsTr("Expected a date (YYYY-MM-DD)")
            if (field.format === "date-time" && isNaN(Date.parse(value)))
                return qsTr("Expected a date and time")
            if (field.options && field.options.length > 0 && field.custom !== true) {
                var found = false
                for (var i = 0; i < field.options.length; i++) {
                    if (field.options[i].value === value) {
                        found = true
                        break
                    }
                }
                if (!found)
                    return qsTr("Select an available option")
            }
            return ""
        }
        if (field.type === "number" || field.type === "integer") {
            if (typeof value !== "number" || !isFinite(value))
                return qsTr("Expected a number")
            if (field.type === "integer" && Math.floor(value) !== value)
                return qsTr("Expected an integer")
            if (typeof field.minimum === "number" && value < field.minimum)
                return qsTr("Must be at least %1").arg(field.minimum)
            if (typeof field.maximum === "number" && value > field.maximum)
                return qsTr("Must be at most %1").arg(field.maximum)
            return ""
        }
        if (field.type === "boolean")
            return typeof value === "boolean" ? "" : qsTr("Expected yes or no")
        if (field.type === "multiselect") {
            if (!(value instanceof Array))
                return qsTr("Expected selections")
            if (field.minItems !== undefined && value.length < field.minItems)
                return qsTr("Select at least %1").arg(field.minItems)
            if (field.maxItems !== undefined && value.length > field.maxItems)
                return qsTr("Select at most %1").arg(field.maxItems)
            if (field.custom !== true && field.options) {
                for (var j = 0; j < value.length; j++) {
                    var ok = false
                    for (var m = 0; m < field.options.length; m++) {
                        if (field.options[m].value === value[j]) {
                            ok = true
                            break
                        }
                    }
                    if (!ok)
                        return qsTr("Select only available options")
                }
            }
        }
        return ""
    }
    function isUrl(s) {
        return /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/.+/.test(s)
    }
    function isDate(s) {
        if (!/^\d{4}-\d{2}-\d{2}$/.test(s))
            return false
        var d = new Date(s + "T00:00:00.000Z")
        if (isNaN(d.getTime()))
            return false
        return d.toISOString().slice(0, 10) === s
    }
    // Check the whole form; returns the first error or an empty string.
    function validateForm() {
        var req = app.pendingForms.length > 0 ? app.pendingForms[0] : null
        if (!req)
            return qsTr("The form is no longer available")
        var fields = req.fields || []
        for (var i = 0; i < fields.length; i++) {
            var f = fields[i]
            if (f.hidden === true)
                continue
            if (!app.fieldActive(f))
                continue
            var e = app.fieldError(f, app.effectiveAnswer(f))
            if (e !== "")
                return e
        }
        return ""
    }
    // Send the answers to the server (`{fieldKey: value}`).
    function submitForm() {
        var req = app.pendingForms.length > 0 ? app.pendingForms[0] : null
        if (!req)
            return
        var err = app.validateForm()
        if (err !== "") {
            app.formError = err
            return
        }
        var answer = {}
        var fields = req.fields || []
        for (var i = 0; i < fields.length; i++) {
            var f = fields[i]
            if (f.hidden === true) {
                // A hidden field is answered with its default.
                if (f.default !== undefined)
                    answer[f.key] = f.default
                continue
            }
            if (!app.fieldActive(f))
                continue
            var v = app.effectiveAnswer(f)
            if (v !== undefined)
                answer[f.key] = v
        }
        bridge.answer_form(req.sessionID, req.id, JSON.stringify(answer))
        app.formOverlayVisible = false
        app.formError = ""
    }
    // Dismiss the form (the server cancels it).
    function cancelForm() {
        var req = app.pendingForms.length > 0 ? app.pendingForms[0] : null
        if (!req)
            return
        // An empty answer means "cancel".
        bridge.answer_form(req.sessionID, req.id, "")
        app.formOverlayVisible = false
        app.formError = ""
    }

    initialPage: Component {
        Page {
            id: mainPage
            Connections {
                target: app
                onRequestPage: pager.currentIndex = index
            }

            // Carousel: [0] Global | [1] Sessions | [2] Chat | [3] Session
            // PagedView gives snap and horizontal swipe (snapMode on Flickable is a bug, see memory).
            PagedView {
                id: pager
                anchors.fill: parent
                currentIndex: 2
                wrapMode: PagedView.NoWrap
                model: [globalPage, sessionsPage, chatPage, sessionSettingsPage]

                delegate: Item {
                    width: PagedView.contentWidth
                    height: PagedView.contentHeight

                    Loader {
                        anchors.fill: parent
                        sourceComponent: modelData
                    }
                }

                Component { id: globalPage; GlobalSettingsPage { appWindow: app } }
                Component { id: sessionsPage; SessionsPage { appWindow: app } }
                Component { id: chatPage; ChatPage { appWindow: app } }
                Component { id: sessionSettingsPage; SessionSettingsPage { appWindow: app } }
            }

            // Dot indicator (SFOS 5.1 has no ready-made PageIndicator — we draw it ourselves).
            Row {
                id: dots
                anchors.horizontalCenter: parent.horizontalCenter
                anchors.top: parent.top
                anchors.topMargin: Theme.paddingMedium
                spacing: Theme.paddingSmall
                visible: pager.count > 1
                opacity: pager.dragging ? 1.0 : Theme.opacityHigh
                z: 10

                Repeater {
                    model: pager.count
                    Rectangle {
                        width: Theme.paddingSmall
                        height: width
                        radius: width / 2
                        color: index === pager.currentIndex ? Theme.primaryColor : Theme.secondaryColor
                    }
                }
            }

            // Agent permission request overlay (on top of the carousel).
            // We put the background dimming in a separate Rectangle WITHOUT opacity
            // on the container: otherwise the text and buttons become transparent.
            Rectangle {
                id: permissionOverlay
                // Over a subagent's page too: its subagent may be the asker.
                parent: app.showingSubsession && pageStack.currentPage ? pageStack.currentPage : mainPage
                visible: app.permissionOverlayVisible && app.currentPermission !== null
                anchors.fill: parent
                color: Qt.rgba(0, 0, 0, 0.65)
                z: 20

                // The card with the request text is almost opaque so it stays readable.
                Rectangle {
                    id: permissionCard
                    anchors.top: parent.top
                    anchors.horizontalCenter: parent.horizontalCenter
                    anchors.topMargin: Theme.paddingLarge
                    width: parent.width - 2 * Theme.horizontalPageMargin
                    height: Math.min(permissionColumn.height + 2 * Theme.paddingMedium,
                                     parent.height - 2 * Theme.paddingLarge)
                    color: Qt.rgba(0.05, 0.05, 0.08, 0.95)
                    radius: Theme.paddingMedium
                    border.color: Theme.primaryColor
                    border.width: 1

                    SilicaFlickable {
                        id: permissionFlick
                        anchors.fill: parent
                        anchors.margins: Theme.paddingMedium
                        contentWidth: width
                        contentHeight: permissionColumn.height
                        flickableDirection: Flickable.VerticalFlick
                        clip: true
                        VerticalScrollDecorator {}

                        Column {
                            id: permissionColumn
                            width: parent.width
                            spacing: Theme.paddingMedium

                        Label {
                            text: qsTr("Agent requests permission")
                            width: parent.width
                            horizontalAlignment: Text.AlignHCenter
                            color: Theme.primaryColor
                            font.pixelSize: app.fs(Theme.fontSizeLarge)
                            font.bold: true
                            wrapMode: Text.WordWrap
                        }

                        // What is asked: the action and the resources.
                        Label {
                            text: app.currentPermission
                                  ? (app.currentPermission.action || "")
                                    + (app.currentPermission.resources
                                       && app.currentPermission.resources.length > 0
                                       ? (": " + app.currentPermission.resources
                                            .map(function (r) { return r }).join(", "))
                                       : "")
                                  : ""
                            width: parent.width
                            horizontalAlignment: Text.AlignHCenter
                            color: Theme.highlightColor
                            wrapMode: Text.WordWrap
                            font.pixelSize: app.fs(Theme.fontSizeMedium)
                        }

                        // The server's own explanation ("Run `rm -rf /`?").
                        Label {
                            visible: app.currentPermission !== null
                                     && app.currentPermission.message !== undefined
                                     && app.currentPermission.message !== ""
                            text: app.currentPermission ? (app.currentPermission.message || "") : ""
                            width: parent.width
                            horizontalAlignment: Text.AlignHCenter
                            color: Theme.secondaryColor
                            wrapMode: Text.WordWrap
                            font.pixelSize: app.fs(Theme.fontSizeSmall)
                        }

                        // What will be remembered if the answer is "always".
                        Label {
                            visible: app.currentPermission !== null
                                     && app.currentPermission.save !== undefined
                                     && app.currentPermission.save !== null
                                     && app.currentPermission.save.length > 0
                            text: app.currentPermission
                                  ? qsTr("Will be remembered: %1")
                                    .arg(app.currentPermission.save.join(", "))
                                  : ""
                            anchors.horizontalCenter: parent.horizontalCenter
                            color: Theme.secondaryColor
                            width: parent.width
                            horizontalAlignment: Text.AlignHCenter
                            wrapMode: Text.Wrap
                            font.pixelSize: app.fs(Theme.fontSizeSmall)
                        }

                        // Which tool asked.
                        Label {
                            visible: app.currentPermission !== null
                                     && app.currentPermission.source !== undefined
                                     && app.currentPermission.source !== null
                                     && app.currentPermission.source.type !== undefined
                            text: app.currentPermission && app.currentPermission.source
                                  ? qsTr("Tool: %1").arg(app.currentPermission.source.id || "")
                                  : ""
                            anchors.horizontalCenter: parent.horizontalCenter
                            color: Theme.secondaryColor
                            width: parent.width
                            horizontalAlignment: Text.AlignHCenter
                            wrapMode: Text.Wrap
                            font.pixelSize: app.fs(Theme.fontSizeSmall)
                        }

                        // The optional reason: the model sees it with the answer.
                        TextField {
                            id: permissionReasonField
                            width: parent.width
                            placeholderText: qsTr("Reason (optional)")
                            text: app.permissionReason
                            onTextChanged: app.permissionReason = text
                            inputMethodHints: Qt.ImhNoPredictiveText
                        }

                        // The answer did not go through — the card stays, so the
                        // request can be answered again.
                        Label {
                            visible: app.permissionError !== ""
                            text: app.permissionError
                            color: Theme.secondaryColor
                            width: parent.width
                            horizontalAlignment: Text.AlignHCenter
                            wrapMode: Text.Wrap
                            font.pixelSize: app.fs(Theme.fontSizeSmall)
                        }

                        Item {
                            width: parent.width
                            height: Theme.paddingSmall
                        }

                        Label {
                            visible: app.permissionAskEach
                            text: qsTr("Ask every time: every request must be answered individually.")
                            width: parent.width
                            horizontalAlignment: Text.AlignHCenter
                            wrapMode: Text.Wrap
                            color: Theme.secondaryColor
                            font.pixelSize: app.fs(Theme.fontSizeSmall)
                        }

                        Button {
                            text: qsTr("Allow once")
                            anchors.horizontalCenter: parent.horizontalCenter
                            enabled: app.currentPermission !== null
                            onClicked: {
                                if (app.currentPermission) {
                                    app.answerPermission(
                                        app.currentPermission.sessionID,
                                        app.currentPermission.id,
                                        app.replyOnce)
                                }
                            }
                        }
                        Button {
                            visible: !app.permissionAskEach
                            text: qsTr("Always allow")
                            anchors.horizontalCenter: parent.horizontalCenter
                            enabled: app.currentPermission !== null
                            onClicked: {
                                if (app.currentPermission) {
                                    app.answerPermission(
                                        app.currentPermission.sessionID,
                                        app.currentPermission.id,
                                        app.replyAlways)
                                }
                            }
                        }
                        Button {
                            text: qsTr("Deny")
                            anchors.horizontalCenter: parent.horizontalCenter
                            enabled: app.currentPermission !== null
                            onClicked: {
                                if (app.currentPermission) {
                                    app.answerPermission(
                                        app.currentPermission.sessionID,
                                        app.currentPermission.id,
                                        app.replyReject)
                                }
                            }
                        }

                        // The rules the server remembers ("always allow") — they
                        // can be revoked here.
                        Column {
                            width: parent.width
                            spacing: Theme.paddingSmall
                            visible: app.savedPermissions.length > 0

                            Label {
                                text: qsTr("Always allowed:")
                                color: Theme.secondaryColor
                                font.pixelSize: app.fs(Theme.fontSizeSmall)
                                font.bold: true
                            }

                            Repeater {
                                model: app.savedPermissions
                                delegate: Row {
                                    width: parent.width
                                    spacing: Theme.paddingSmall

                                    Label {
                                        width: parent.width - Theme.itemSizeSmall * 2
                                        text: (modelData.action || "")
                                              + (modelData.resource
                                                 ? " / " + modelData.resource : "")
                                        color: Theme.highlightColor
                                        font.pixelSize: app.fs(Theme.fontSizeSmall)
                                        wrapMode: Text.Wrap
                                    }

                                    Button {
                                        text: qsTr("Revoke")
                                        onClicked: app.removeSavedPermission(modelData.id)
                                    }
                                }
                            }
                        }

                        // More requests are waiting.
                        Label {
                            visible: app.pendingPermissions.length > 1
                            text: qsTr("+%1 more waiting").arg(app.pendingPermissions.length - 1)
                            color: Theme.secondaryColor
                            width: parent.width
                            horizontalAlignment: Text.AlignHCenter
                            wrapMode: Text.Wrap
                            font.pixelSize: app.fs(Theme.fontSizeSmall)
                        }
                    }
                }
            }
        }

            // Model form overlay (higher z than the permission card).
            Rectangle {
                id: formOverlay
                parent: app.showingSubsession && pageStack.currentPage ? pageStack.currentPage : mainPage
                visible: app.formOverlayVisible && app.pendingForms.length > 0
                         && app.pendingForms[0] !== undefined
                anchors.fill: parent
                color: Qt.rgba(0, 0, 0, 0.7)
                z: 25

                Rectangle {
                    id: formCard
                    anchors.top: parent.top
                    anchors.horizontalCenter: parent.horizontalCenter
                    anchors.topMargin: Theme.paddingLarge
                    width: parent.width - 2 * Theme.horizontalPageMargin
                    height: Math.min(formColumn.height + 2 * Theme.paddingMedium,
                                     parent.height - 2 * Theme.paddingLarge)
                    color: Qt.rgba(0.05, 0.05, 0.08, 0.97)
                    radius: Theme.paddingMedium
                    border.color: Theme.primaryColor
                    border.width: 1

                    Flickable {
                        anchors.fill: parent
                        anchors.margins: Theme.paddingMedium
                        contentWidth: width
                        contentHeight: formColumn.height
                        flickableDirection: Flickable.VerticalFlick

                        Column {
                            id: formColumn
                            width: parent.width
                            spacing: Theme.paddingMedium

                            Label {
                                width: parent.width
                                text: app.pendingForms.length > 0
                                      && app.pendingForms[0].title !== undefined
                                      && app.pendingForms[0].title !== ""
                                      ? app.pendingForms[0].title
                                      : qsTr("Model asks a question")
                                color: Theme.primaryColor
                                font.pixelSize: app.fs(Theme.fontSizeLarge)
                                font.bold: true
                                wrapMode: Text.Wrap
                            }

                            Repeater {
                                model: app.formFieldsCache

                                delegate: Column {
                                    id: fieldCol
                                    property var field: modelData
                                    width: parent.width
                                    spacing: Theme.paddingSmall
                                    // A field whose `when` condition does not
                                    // hold is hidden (and not answered).
                                    visible: app.fieldActive(fieldCol.field)

                                    Label {
                                        width: parent.width
                                        visible: text !== ""
                                        text: (fieldCol.field.title !== undefined
                                               && fieldCol.field.title !== ""
                                               ? fieldCol.field.title : fieldCol.field.key)
                                              + (fieldCol.field.required === true ? " *" : "")
                                        color: Theme.primaryColor
                                        font.pixelSize: app.fs(Theme.fontSizeMedium)
                                        font.bold: true
                                        wrapMode: Text.Wrap
                                    }
                                    Label {
                                        width: parent.width
                                        visible: fieldCol.field.description !== undefined
                                                 && fieldCol.field.description !== ""
                                        text: fieldCol.field.description !== undefined
                                              ? fieldCol.field.description : ""
                                        font.pixelSize: app.fs(Theme.fontSizeSmall)
                                        color: Theme.secondaryColor
                                        wrapMode: Text.Wrap
                                    }

                                    // The options of the field (a boolean is a
                                    // Yes/No choice, a multiselect keeps several).
                                    Repeater {
                                        model: app.fieldOptions(fieldCol.field)

                                        BackgroundItem {
                                            width: parent.width
                                            height: optCol.height + Theme.paddingSmall
                                            onClicked: app.toggleOption(fieldCol.field, modelData.value)

                                            Column {
                                                id: optCol
                                                width: parent.width
                                                anchors.verticalCenter: parent.verticalCenter
                                                Label {
                                                    width: parent.width
                                                    text: (app.isOptionSelected(fieldCol.field, modelData.value)
                                                           ? "\u2713  " : "") + modelData.label
                                                    color: app.isOptionSelected(fieldCol.field, modelData.value)
                                                           ? Theme.primaryColor
                                                           : Theme.highlightColor
                                                    font.bold: app.isOptionSelected(fieldCol.field, modelData.value)
                                                    wrapMode: Text.Wrap
                                                }
                                                Label {
                                                    width: parent.width
                                                    visible: modelData.description !== undefined
                                                             && modelData.description !== ""
                                                    text: modelData.description !== undefined
                                                          ? modelData.description : ""
                                                    font.pixelSize: app.fs(Theme.fontSizeSmall)
                                                    color: Theme.secondaryColor
                                                    wrapMode: Text.Wrap
                                                }
                                            }
                                        }
                                    }

                                    // The value of a text/number field.
                                    TextField {
                                        width: parent.width
                                        visible: fieldCol.field.type === "string"
                                                 && !(fieldCol.field.options
                                                      && fieldCol.field.options.length > 0)
                                                 || fieldCol.field.type === "number"
                                                 || fieldCol.field.type === "integer"
                                        placeholderText: fieldCol.field.placeholder !== undefined
                                                         && fieldCol.field.placeholder !== ""
                                            ? fieldCol.field.placeholder : qsTr("Your answer…")
                                        inputMethodHints: fieldCol.field.type === "number"
                                            || fieldCol.field.type === "integer"
                                            ? Qt.ImhFormattedNumbers : Qt.ImhNoPredictiveText
                                        Component.onCompleted: text = app.fieldTextValue(fieldCol.field)
                                        onTextChanged: app.setFieldText(fieldCol.field, text)
                                    }

                                    // The own answer (the field allows a custom value).
                                    TextField {
                                        width: parent.width
                                        visible: fieldCol.field.custom === true
                                                 && (fieldCol.field.type === "string"
                                                     || fieldCol.field.type === "multiselect")
                                        placeholderText: qsTr("Your own answer…")
                                        Component.onCompleted: text = app.fieldCustomValue(fieldCol.field)
                                        onTextChanged: app.setFieldCustom(fieldCol.field, text)
                                    }

                                    // An external step: open the link, then confirm it.
                                    Column {
                                        width: parent.width
                                        spacing: Theme.paddingSmall
                                        visible: fieldCol.field.type === "external"

                                        BackgroundItem {
                                            width: parent.width
                                            height: Theme.itemSizeSmall
                                            onClicked: app.openFieldUrl(fieldCol.field)

                                            Label {
                                                anchors.verticalCenter: parent.verticalCenter
                                                anchors.left: parent.left
                                                anchors.right: parent.right
                                                anchors.leftMargin: Theme.horizontalPageMargin
                                                anchors.rightMargin: Theme.horizontalPageMargin
                                                text: fieldCol.field.url !== undefined
                                                      ? fieldCol.field.url : ""
                                                color: Theme.highlightColor
                                                elide: Text.ElideRight
                                            }
                                        }
                                        BackgroundItem {
                                            width: parent.width
                                            height: Theme.itemSizeSmall
                                            onClicked: app.acknowledgeField(fieldCol.field)

                                            Label {
                                                anchors.verticalCenter: parent.verticalCenter
                                                anchors.left: parent.left
                                                anchors.right: parent.right
                                                anchors.leftMargin: Theme.horizontalPageMargin
                                                anchors.rightMargin: Theme.horizontalPageMargin
                                                text: (app.fieldAcknowledged(fieldCol.field)
                                                       ? "\u2713  " : "")
                                                      + qsTr("I have completed this step")
                                                color: app.fieldAcknowledged(fieldCol.field)
                                                       ? Theme.primaryColor
                                                       : Theme.highlightColor
                                                font.bold: app.fieldAcknowledged(fieldCol.field)
                                                elide: Text.ElideRight
                                            }
                                        }
                                    }
                                }
                            }

                            Label {
                                width: parent.width
                                visible: app.formError !== ""
                                text: app.formError
                                color: "#f44336"
                                font.pixelSize: app.fs(Theme.fontSizeSmall)
                                wrapMode: Text.Wrap
                            }

                            Button {
                                width: parent.width
                                text: qsTr("Answer")
                                onClicked: app.submitForm()
                            }
                            Button {
                                width: parent.width
                                text: qsTr("Cancel")
                                onClicked: app.cancelForm()
                            }
                        }
                    }
                }
            }
        }
    }

    // ── Cover (обложка свернутого приложения) ──────────────────────────
    // Shown on the home screen while the app is backgrounded: the text of the
    // last agent answer plus two quick actions. "＋" — new session; the second
    // action composes a new prompt — its icon follows the input mode:
    //  mic (voice/text+PTT) — start dictation,  pen/text-only — focus the input.
    // Inline component (not a separate file) so the closure over `app`, the
    // theme and `qsTr` all work in the cover context.
    Component {
        id: coverComponent
        CoverBackground {
            id: coverRoot

            // The most recent *agent* answer from the feed as plain text:
            // skips user lines, thinking, errors and service notices; strips
            // light markdown. "" when there is none yet.
            function lastAnswer() {
                var arr = app.messages
                for (var i = arr.length - 1; i >= 0; i--) {
                    var raw = "" + arr[i]
                    var body = app.stripPartId(app.stripTs(raw))
                    if (raw === "" || body === "")
                        continue
                    if (app.lineIs(body, app.kUserPrefix)) continue
                    if (app.lineIs(body, app.kThinkTag)) continue
                    if (app.lineIs(body, app.kErrTag)) continue
                    if (app.lineIs(body, app.kSvcTag)) continue
                    var t = body.replace(/```[\w+-]*\n?/g, "")
                                .replace(/\n```/g, "")
                                .replace(/[`#*_>]/g, "")
                    t = t.replace(/\s+/g, " ").trim()
                    if (t === "")
                        continue
                    return t.length > 180 ? t.substring(0, 180) + "…" : t
                }
                return ""
            }
            // Keep the answer text current while the chat streams.
            Connections {
                target: app
                onMessagesChanged: answerLbl.text = coverRoot.lastAnswer()
            }

            Column {
                anchors {
                    left: parent.left
                    right: parent.right
                    top: parent.top
                    topMargin: Theme.paddingMedium
                }
                spacing: Theme.paddingSmall

                Label {
                    text: "opencode"
                    font.pixelSize: app.fs(Theme.fontSizeMedium)
                    color: Theme.highlightColor
                }
                Label {
                    text: app.statusBase(app.statusText) === "busy"
                          ? qsTr("Working…") : qsTr("Ready")
                    font.pixelSize: app.fs(Theme.fontSizeSmall)
                    color: app.statusBase(app.statusText) === "busy"
                           ? Theme.highlightColor : Theme.secondaryColor
                }
                Label {
                    id: answerLbl
                    width: parent.width
                    wrapMode: Text.Wrap
                    font.pixelSize: app.fs(Theme.fontSizeExtraSmall)
                    color: Theme.secondaryColor
                    text: coverRoot.lastAnswer()
                    horizontalAlignment: Text.AlignLeft
                }
            }

            CoverActionList {
                // Single action — the icon follows what the user needs most:
                // while TTS is active → stop (silences playback WITHOUT pulling
                // the app to the foreground); otherwise by input mode:
                // text-only → pen (opens the app, focuses the prompt input);
                // voice/text+PTT → mic (starts a dictation).
                CoverAction {
                    iconSource: (app.ttsPlaying || app.ttsSynth)
                                ? "image://theme/icon-m-stop"
                                : (app.inputMode === "text"
                                   ? "image://theme/icon-m-edit"
                                   : "image://theme/icon-m-mic")
                    onTriggered: {
                        if (app.ttsPlaying || app.ttsSynth) {
                            app.stopTts()
                            return
                        }
                        app.activate()
                        // A subagent's page is read-only.
                        if (app.showingSubsession)
                            return
                        if (app.inputMode === "text")
                            app.quickComposeRequested()
                        else
                            app.startQuickDictation()
                    }
                }
            }
        }
    }

    Component {
        id: sessionNameDialogComponent
        Dialog {
            id: nameDlg
            property string mode: "new"
            property string sessionId
            property string currentTitle
            readonly property string acceptLabel: mode === "new" ? qsTr("Create")
                                                                 : qsTr("Rename")

            canAccept: mode === "new" || titleField.text.trim().length > 0
            onAccepted: {
                if (mode === "new")
                    app.newSession(titleField.text.trim())
                else
                    app.renameSession(sessionId, titleField.text.trim())
            }
            onStatusChanged: {
                if (status === PageStatus.Active) {
                    titleField.forceActiveFocus()
                }
            }

            Column {
                width: parent.width

                DialogHeader {
                    acceptText: nameDlg.acceptLabel
                    title: nameDlg.mode === "new" ? qsTr("New session")
                                                  : qsTr("Session name")
                }
                TextField {
                    id: titleField
                    width: parent.width
                    label: nameDlg.mode === "new" ? qsTr("Session name (optional)")
                                                  : qsTr("Session name")
                    placeholderText: nameDlg.mode === "new"
                                     ? qsTr("Leave empty to name automatically")
                                     : ""
                    text: nameDlg.currentTitle ? nameDlg.currentTitle : ""
                    inputMethodHints: Qt.ImhNoPredictiveText
                    EnterKey.enabled: nameDlg.canAccept
                    EnterKey.iconSource: "image://theme/icon-m-enter-accept"
                    EnterKey.onClicked: nameDlg.accept()
                }
            }
        }
    }

    // Session-name dialog, shared by "create new session" and "rename session"
}

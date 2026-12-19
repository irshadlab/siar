// NOT COMPILED AND NEVER RUN. Written on Linux with no Xcode: expect to fix API details.
//
// iOS shell for siar-call-platform. It forwards CallKit/PushKit callbacks into the C ABI and
// executes the commands the bridge returns. It contains no call logic of its own.
//
// The rule that matters: a VoIP push MUST be answered with reportNewIncomingCall before the push
// handler returns, or iOS terminates the app. The bridge guarantees that every push produces a
// ReportIncoming command in the same call, so the order below (event in, drain, report, then
// completion) must not be changed.

import CallKit
import PushKit
import AVFoundation

final class SiarCallShell: NSObject, CXProviderDelegate, PKPushRegistryDelegate {
    private let bridge: OpaquePointer            // SiarBridge*, shared with the Rust app core
    private let provider: CXProvider
    private let controller = CXCallController()

    init(bridge: OpaquePointer) {
        self.bridge = bridge
        let cfg = CXProviderConfiguration()
        cfg.supportsVideo = true
        cfg.maximumCallsPerCallGroup = 1
        cfg.supportedHandleTypes = [.generic]
        provider = CXProvider(configuration: cfg)
        super.init()
        provider.setDelegate(self, queue: nil)
    }

    private func now() -> UInt64 { UInt64(Date().timeIntervalSince1970 * 1000) }

    private func send(_ tag: UInt32, os: UUID, _ fill: (inout SiarOsEvent) -> Void = { _ in }) {
        var e = SiarOsEvent()
        e.tag = tag
        e.os = os.uuid
        fill(&e)
        _ = siar_bridge_on_event(bridge, now(), &e)
        drain()
    }

    /// Execute every command the bridge has queued.
    func drain() {
        var c = SiarOsCommand()
        while siar_bridge_next_command(bridge, &c) == 1 {
            let id = UUID(uuid: c.os)
            switch Int(c.tag) {
            case SIAR_CMD_REPORT_INCOMING:
                let u = CXCallUpdate()
                u.hasVideo = c.kind == 1
                u.remoteHandle = CXHandle(type: .generic, value: "siar")
                provider.reportNewIncomingCall(with: id, update: u) { _ in }
            case SIAR_CMD_UPDATE_INCOMING:
                let u = CXCallUpdate()
                u.hasVideo = c.kind == 1
                provider.reportCall(with: id, updated: u)
            case SIAR_CMD_REPORT_OUTGOING_STARTED:
                provider.reportOutgoingCall(with: id, startedConnectingAt: Date())
            case SIAR_CMD_REPORT_CONNECTED:
                provider.reportOutgoingCall(with: id, connectedAt: Date())
            case SIAR_CMD_REPORT_ENDED:
                let reason: CXCallEndedReason = [.failed, .remoteEnded, .unanswered, .answeredElsewhere, .declinedElsewhere][min(Int(c.reason), 4)]
                provider.reportCall(with: id, endedAt: Date(), reason: reason)
            case SIAR_CMD_REPORT_HELD, SIAR_CMD_REPORT_MUTED, SIAR_CMD_REQUEST_PERMISSIONS, SIAR_CMD_POST_MISSED_CALL:
                break // TODO: CXSetHeldCallAction via controller; AVAudioSession.requestRecordPermission; UNUserNotification
            default: break
            }
        }
    }

    // MARK: PushKit — the handler must report before returning
    func pushRegistry(_ r: PKPushRegistry, didReceiveIncomingPushWith payload: PKPushPayload, for type: PKPushType, completion: @escaping () -> Void) {
        let token = UInt64((payload.dictionaryPayload["call"] as? Int) ?? 0)
        send(UInt32(SIAR_EV_PUSH), os: UUID()) { $0.token = token }   // drain() reports to CallKit synchronously
        completion()
    }
    func pushRegistry(_ r: PKPushRegistry, didUpdate credentials: PKPushCredentials, for type: PKPushType) {}

    // MARK: CallKit actions
    func providerDidReset(_ provider: CXProvider) { send(UInt32(SIAR_EV_PROVIDER_RESET), os: UUID()) }
    func provider(_ p: CXProvider, perform a: CXAnswerCallAction) { send(UInt32(SIAR_EV_USER_ANSWERED), os: a.callUUID); a.fulfill() }
    func provider(_ p: CXProvider, perform a: CXEndCallAction) { send(UInt32(SIAR_EV_USER_ENDED), os: a.callUUID); a.fulfill() }
    func provider(_ p: CXProvider, perform a: CXSetHeldCallAction) { send(UInt32(SIAR_EV_SET_HELD), os: a.callUUID) { $0.flag = a.isOnHold ? 1 : 0 }; a.fulfill() }
    func provider(_ p: CXProvider, perform a: CXSetMutedCallAction) { send(UInt32(SIAR_EV_SET_MUTED), os: a.callUUID) { $0.flag = a.isMuted ? 1 : 0 }; a.fulfill() }
    func provider(_ p: CXProvider, didActivate s: AVAudioSession) { send(UInt32(SIAR_EV_AUDIO_SESSION), os: UUID()) { $0.flag = 1 } }
    func provider(_ p: CXProvider, didDeactivate s: AVAudioSession) { send(UInt32(SIAR_EV_AUDIO_SESSION), os: UUID()) { $0.flag = 0 } }
}

// NOT COMPILED AND NEVER RUN. Written on Linux with no Android SDK: expect to fix API details.
//
// Android shell for siar-call-platform (self-managed Telecom connections). It forwards Telecom
// callbacks to the native bridge (see jni_bridge.rs) and executes the commands the bridge returns.
// No call logic lives here. A high-priority push must start this service in the foreground
// within seconds; the bridge reports the placeholder call immediately for the same reason it
// does on iOS.

package im.siar.call

import android.telecom.Connection
import android.telecom.ConnectionRequest
import android.telecom.ConnectionService
import android.telecom.DisconnectCause
import android.telecom.PhoneAccountHandle
import java.util.UUID

object NativeBridge {
    init { System.loadLibrary("siar_call_platform") }
    /** tag/fields as in include/siar_call_bridge.h; returns 0 on success. */
    external fun onEvent(handle: Long, nowMs: Long, tag: Int, os: ByteArray, flag: Int, token: Long): Int
    external fun poll(handle: Long, nowMs: Long): Int
    /** Next command as [tag, reason, flag, kind] followed by 16 os bytes, or null. */
    external fun nextCommand(handle: Long): ByteArray?
}

class SiarConnection(private val bridge: Long, val os: ByteArray) : Connection() {
    init { connectionProperties = PROPERTY_SELF_MANAGED }
    private fun send(tag: Int, flag: Int = 0) { NativeBridge.onEvent(bridge, System.currentTimeMillis(), tag, os, flag, 0L); SiarConnectionService.drain(bridge) }
    override fun onAnswer() = send(2)                 // SIAR_EV_USER_ANSWERED
    override fun onDisconnect() = send(3)             // SIAR_EV_USER_ENDED
    override fun onReject() = send(3)
    override fun onHold() = send(4, 1)                // SIAR_EV_SET_HELD
    override fun onUnhold() = send(4, 0)
    override fun onMuteStateChanged(isMuted: Boolean) = send(5, if (isMuted) 1 else 0)
}

class SiarConnectionService : ConnectionService() {
    companion object {
        val connections = HashMap<List<Byte>, SiarConnection>()
        var bridgeHandle: Long = 0

        /** Execute every command the bridge queued. */
        fun drain(bridge: Long) {
            while (true) {
                val c = NativeBridge.nextCommand(bridge) ?: return
                val tag = c[0].toInt(); val reason = c[1].toInt()
                val conn = connections[c.copyOfRange(4, 20).toList()] ?: continue
                when (tag) {
                    4 -> conn.setActive()                                   // ReportConnected
                    5 -> {                                                  // ReportEnded
                        val cause = when (reason) {
                            1 -> DisconnectCause.REMOTE
                            2 -> DisconnectCause.MISSED
                            3 -> DisconnectCause.ANSWERED_ELSEWHERE
                            4 -> DisconnectCause.REJECTED
                            else -> DisconnectCause.ERROR
                        }
                        conn.setDisconnected(DisconnectCause(cause)); conn.destroy()
                    }
                    6 -> if (c[2].toInt() == 1) conn.setOnHold() else conn.setActive()   // ReportHeld
                    // 1 ReportIncoming / 2 UpdateIncoming: the connection already exists (created in
                    // onCreateIncomingConnection); 8 RequestPermissions / 9 PostMissedCall: app UI.
                }
            }
        }
    }

    override fun onCreateIncomingConnection(account: PhoneAccountHandle?, request: ConnectionRequest?): Connection {
        val os = UUID.randomUUID().let { u -> ByteArray(16).also { b -> java.nio.ByteBuffer.wrap(b).putLong(u.mostSignificantBits).putLong(u.leastSignificantBits) } }
        val conn = SiarConnection(bridgeHandle, os)
        connections[os.toList()] = conn
        conn.setRinging()
        NativeBridge.onEvent(bridgeHandle, System.currentTimeMillis(), 1 /* SIAR_EV_PUSH */, os, 0, request?.extras?.getLong("call") ?: 0L)
        drain(bridgeHandle)
        return conn
    }
}

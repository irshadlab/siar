/* C ABI of siar-call-platform's bridge. Matches src/ffi.rs; codes are fixed, never renumber. */
#ifndef SIAR_CALL_BRIDGE_H
#define SIAR_CALL_BRIDGE_H
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

typedef struct SiarBridge SiarBridge;

typedef struct {            /* 56 bytes, align 8 */
  uint32_t tag;
  uint8_t  os[16];
  uint8_t  account[16];
  uint64_t token;
  uint8_t  kind;            /* 0 audio, 1 video, 2 screen share */
  uint8_t  route;           /* 0 earpiece, 1 speaker, 2 bluetooth, 3 wired */
  uint8_t  flag;            /* held / muted / granted */
  uint8_t  microphone;
  uint8_t  camera;
} SiarOsEvent;

typedef struct {            /* 44 bytes, align 4 */
  uint32_t tag;
  uint8_t  os[16];
  uint8_t  account[16];
  uint8_t  kind;            /* 255 = not known yet */
  uint8_t  reason;          /* 0 failed, 1 remote ended, 2 unanswered, 3 answered elsewhere, 4 declined elsewhere */
  uint8_t  flag;
  uint8_t  microphone;
  uint8_t  camera;
} SiarOsCommand;

enum { SIAR_EV_PUSH = 1, SIAR_EV_USER_ANSWERED, SIAR_EV_USER_ENDED, SIAR_EV_SET_HELD, SIAR_EV_SET_MUTED,
       SIAR_EV_AUDIO_SESSION, SIAR_EV_ROUTE_CHANGED, SIAR_EV_PERMISSION_RESULT, SIAR_EV_START_CALL, SIAR_EV_PROVIDER_RESET };
enum { SIAR_CMD_REPORT_INCOMING = 1, SIAR_CMD_UPDATE_INCOMING, SIAR_CMD_REPORT_OUTGOING_STARTED, SIAR_CMD_REPORT_CONNECTED,
       SIAR_CMD_REPORT_ENDED, SIAR_CMD_REPORT_HELD, SIAR_CMD_REPORT_MUTED, SIAR_CMD_REQUEST_PERMISSIONS, SIAR_CMD_POST_MISSED_CALL };

SiarBridge* siar_bridge_new(void);
void        siar_bridge_free(SiarBridge*);
int32_t     siar_bridge_on_event(SiarBridge*, uint64_t now_ms, const SiarOsEvent*);   /* 0 ok, -1 null, -2 bad event, -3 panic */
int32_t     siar_bridge_poll(SiarBridge*, uint64_t now_ms);
int32_t     siar_bridge_next_command(SiarBridge*, SiarOsCommand* out);                /* 1 filled, 0 none */

#ifdef __cplusplus
}
#endif
#endif

#pragma once
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
// UTF-8 strings have explicit lengths and stay owned by the caller.
// All calls are nonblocking. Only close invalidates a session handle.
uint64_t desk_open(const uint8_t *origin, uint32_t len);
// Direct TLS RDP. Local JSON only, never sent to the Desk server.
uint64_t desk_rdp_open(const uint8_t *json, uint32_t len);
int32_t desk_poll(uint64_t id, uint8_t *dst, uint32_t capacity);
int32_t desk_reply(uint64_t id, uint64_t request, const uint8_t *json, uint32_t len);
// 0 focus lost, 1 move, 2/3 button down/up, 4 wheel, 5/6 USB HID key down/up, 7 Windows SAS request.
int32_t desk_input(uint64_t id, uint64_t generation, uint32_t kind, uint32_t code, double x, double y);
// Latest BGRA frame, top to bottom. Dimensions are output on every call.
// Returns 0 if empty, -1 for size query or insufficient buffer, 1 on success.
int32_t desk_frame_copy(uint64_t id, uint8_t *dst, uint32_t capacity,
                        uint32_t stride, uint32_t *width, uint32_t *height);
void desk_stop(uint64_t id);
void desk_close(uint64_t id);
#ifdef __cplusplus
}
#endif

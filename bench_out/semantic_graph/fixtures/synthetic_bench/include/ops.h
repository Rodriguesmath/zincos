#ifndef SYNTHETIC_OPS_H
#define SYNTHETIC_OPS_H

#include <stdint.h>

typedef int (*frame_cb_t)(const uint8_t *data, uint32_t len);

typedef struct ops_t {
    uint32_t id;
    frame_cb_t on_frame;
} ops_t;

int handle_frame_a(const uint8_t *data, uint32_t len);
int handle_frame_b(const uint8_t *data, uint32_t len);
void bad_sig_cb(int x);
int invoke_ops(ops_t *ops, const uint8_t *data, uint32_t len);

#endif

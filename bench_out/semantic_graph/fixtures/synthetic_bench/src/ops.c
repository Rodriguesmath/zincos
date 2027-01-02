#include "ops.h"

int handle_frame_a(const uint8_t *data, uint32_t len) {
    (void)data;
    return (int)len + 1;
}

int handle_frame_b(const uint8_t *data, uint32_t len) {
    (void)data;
    return (int)len + 2;
}

void bad_sig_cb(int x) {
    (void)x;
}

void register_ops_a(ops_t *ops) {
    ops->id = 1u;
    ops->on_frame = handle_frame_a;
}

void register_ops_b(ops_t *ops) {
    ops->id = 2u;
    ops->on_frame = handle_frame_b;
}

void try_register_bad(ops_t *ops) {
    /* intentionally mismatched signature */
    ops->on_frame = (frame_cb_t)bad_sig_cb;
}

int invoke_ops(ops_t *ops, const uint8_t *data, uint32_t len) {
    if (ops && ops->on_frame) {
        return ops->on_frame(data, len);
    }
    return -1;
}

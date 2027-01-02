/* Bit-banged I2C master for the sensor bus. */

#include "i2c.h"

static void delay(void) {
    for (volatile int i = 0; i < 40; i++) {
    }
}

static void scl_high(const struct i2c_bus *b) { b->set_scl(1); delay(); }
static void scl_low(const struct i2c_bus *b) { b->set_scl(0); delay(); }

void i2c_start(const struct i2c_bus *b) {
    b->set_sda(1);
    scl_high(b);
    b->set_sda(0);
    scl_low(b);
}

int i2c_write_byte(const struct i2c_bus *b, uint8_t byte) {
    for (int bit = 7; bit >= 0; bit--) {
        b->set_sda((byte >> bit) & 1);
        scl_high(b);
        scl_low(b);
    }
    return 0;
}

int i2c_read(int bus, uint8_t reg, uint8_t *dst, unsigned len) {
    (void)bus;
    (void)reg;
    for (unsigned i = 0; i < len; i++) dst[i] = 0;
    return 0;
}

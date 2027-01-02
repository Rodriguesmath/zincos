/* Sensor bus interface shared by the drivers. */

#ifndef SENSOR_BUS_H
#define SENSOR_BUS_H

#include <stdint.h>

struct i2c_bus {
    void (*set_scl)(int level);
    void (*set_sda)(int level);
    int (*read_sda)(void);
};

int i2c_read(int bus, uint8_t reg, uint8_t *dst, unsigned len);
int i2c_write_byte(const struct i2c_bus *b, uint8_t byte);
void i2c_start(const struct i2c_bus *b);

#endif

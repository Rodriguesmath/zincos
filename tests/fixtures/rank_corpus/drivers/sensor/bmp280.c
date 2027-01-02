/* BMP280 pressure and temperature driver over I2C. */

#include <stdint.h>
#include "i2c.h"

#define BMP280_REG_CTRL_MEAS 0xF4
#define BMP280_REG_CONFIG    0xF5
#define BMP280_REG_DATA      0xF7

static int32_t comp_temp(int32_t adc, int32_t t_fine[1], const int32_t cal[3]) {
    int32_t var1 = ((((adc >> 3) - (cal[0] << 1))) * cal[1]) >> 11;
    int32_t var2 = (((((adc >> 4) - cal[0]) * ((adc >> 4) - cal[0])) >> 12) * cal[2]) >> 14;
    t_fine[0] = var1 + var2;
    return (t_fine[0] * 5 + 128) >> 8;
}

int bmp280_read_temperature(int bus, int32_t t_fine[1], const int32_t cal[3]) {
    uint8_t raw[3] = {0};
    if (i2c_read(bus, BMP280_REG_DATA, raw, sizeof raw) != 0) {
        return -1;
    }
    int32_t adc = ((int32_t)raw[0] << 12) | ((int32_t)raw[1] << 4) | (raw[2] >> 4);
    return comp_temp(adc, t_fine, cal);
}

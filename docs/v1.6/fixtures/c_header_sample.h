/* ==================================================================== */
/* Device Constants & I2C Addresses (Bosch Datasheet Section 5.2)       */
/* ==================================================================== */
#define BMP280_I2C_ADDR_PRIM 0x76U
#define BMP280_REG_CHIP_ID   0xD0U

/* Function-like macro (must NOT be reported as a function declaration) */
#define BMP280_IS_ERR(st) ((st) != BMP280_OK)

typedef enum {
    BMP280_OK = 0,
    BMP280_ERR = -1
} bmp280_status_t;

typedef struct {
    int32_t t_fine;
    uint8_t dev_addr;
} bmp280_t;

typedef int8_t (*bmp280_read_fp)(uint8_t dev_addr, uint8_t reg_addr, uint8_t *data, uint16_t len);

/* Exact Bosch Compensation Formulas (Datasheet Section 8.1 / 8.2)      */
/* ==================================================================== */
bmp280_status_t bmp280_init(bmp280_t *dev);
bmp280_status_t bmp280_read_data(
    bmp280_t *dev,
    float *temperature_c,
    float *pressure_pa
);

/* DMA transfer descriptors for streaming sensor samples. */

#include <stdint.h>

struct dma_desc {
    uint32_t src;
    uint32_t dst;
    uint16_t len;
    uint8_t channel;
    uint8_t busy;
};

static struct dma_desc ring[8];
static unsigned head;

int dma_submit(uint32_t src, uint32_t dst, uint16_t len) {
    struct dma_desc *d = &ring[head % 8];
    if (d->busy) {
        return -1;
    }
    d->src = src;
    d->dst = dst;
    d->len = len;
    d->channel = (uint8_t)(head % 8);
    d->busy = 1;
    head++;
    return d->channel;
}

void dma_irq_handler(uint8_t channel) {
    ring[channel % 8].busy = 0;
}

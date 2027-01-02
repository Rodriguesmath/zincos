// Retry policy with exponential backoff and jitter.

package pipeline

import (
	"math/rand"
	"time"
)

type Policy struct {
	Attempts int
	Base     time.Duration
	Max      time.Duration
}

func (p Policy) delay(attempt int) time.Duration {
	d := p.Base << attempt
	if d > p.Max {
		d = p.Max
	}
	return d + time.Duration(rand.Int63n(int64(p.Base)))
}

// Do runs fn until it succeeds or the attempt budget is exhausted.
func (p Policy) Do(fn func() error) error {
	var err error
	for i := 0; i < p.Attempts; i++ {
		if err = fn(); err == nil {
			return nil
		}
		time.Sleep(p.delay(i))
	}
	return err
}

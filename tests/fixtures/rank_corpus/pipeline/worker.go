// Worker pool executing queued jobs with a concurrency cap.

package pipeline

import "sync"

type Job func() error

type Pool struct {
	Size int
	mu   sync.Mutex
	err  error
}

// Run drains the queue and keeps the first error encountered.
func (p *Pool) Run(jobs []Job) error {
	sem := make(chan struct{}, p.Size)
	var wg sync.WaitGroup
	for _, job := range jobs {
		wg.Add(1)
		sem <- struct{}{}
		go func(j Job) {
			defer wg.Done()
			defer func() { <-sem }()
			if err := j(); err != nil {
				p.mu.Lock()
				if p.err == nil {
					p.err = err
				}
				p.mu.Unlock()
			}
		}(job)
	}
	wg.Wait()
	return p.err
}

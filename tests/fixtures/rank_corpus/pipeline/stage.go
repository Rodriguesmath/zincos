// Ordered pipeline stages executed with bounded concurrency.

package pipeline

import "sync"

type Stage func(in int) (int, error)

type Runner struct {
	Stages []Stage
	FanOut int
}

func (r Runner) Run(inputs []int) ([]int, error) {
	out := inputs
	for _, stage := range r.Stages {
		var (
			wg    sync.WaitGroup
			mu    sync.Mutex
			next  []int
			first error
		)
		sem := make(chan struct{}, r.FanOut)
		for _, in := range out {
			wg.Add(1)
			sem <- struct{}{}
			go func(v int) {
				defer wg.Done()
				defer func() { <-sem }()
				res, err := stage(v)
				mu.Lock()
				defer mu.Unlock()
				if err != nil && first == nil {
					first = err
				}
				if err == nil {
					next = append(next, res)
				}
			}(in)
		}
		wg.Wait()
		if first != nil {
			return nil, first
		}
		out = next
	}
	return out, nil
}

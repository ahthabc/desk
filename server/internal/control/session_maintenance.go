package control

import (
	"log"
	"time"
)

// StartSessionSweeper 在服务启动时调用一次。返回的停止函数等待本轮事务结束，
// 使服务能在收尾协程退出后再关闭数据库。
func (s *Server) StartSessionSweeper() func() {
	return s.startSessionSweeper(30 * time.Second)
}

func (s *Server) startSessionSweeper(interval time.Duration) func() {
	stop, done := make(chan struct{}), make(chan struct{})
	go func() {
		defer close(done)
		ticker := time.NewTicker(interval)
		defer ticker.Stop()
		for {
			select {
			case <-stop:
				return
			case <-ticker.C:
				if err := s.sweepSessions(); err != nil {
					log.Print("会话超时收尾失败，将在下一轮重试")
				}
			}
		}
	}()
	return func() { close(stop); <-done }
}

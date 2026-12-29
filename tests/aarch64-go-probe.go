// Exercise timers, goroutines and pipe syscalls on AArch64 Redox.
package main

import (
	"fmt"
	"io"
	"os"
	"runtime"
	"time"
)

func main() {
	if runtime.GOOS != "redox" || runtime.GOARCH != "arm64" {
		panic("expected redox/arm64")
	}
	reader, writer, err := os.Pipe()
	if err != nil {
		panic(err)
	}
	defer reader.Close()
	done := make(chan string)
	go func() {
		data, err := io.ReadAll(reader)
		if err != nil {
			panic(err)
		}
		done <- string(data)
	}()
	go func() {
		time.Sleep(50 * time.Millisecond)
		if _, err := io.WriteString(writer, "redox"); err != nil {
			panic(err)
		}
		if err := writer.Close(); err != nil {
			panic(err)
		}
	}()
	select {
	case got := <-done:
		if got != "redox" {
			panic("pipe data mismatch")
		}
	case <-time.After(5 * time.Second):
		panic("pipe timeout")
	}
	fmt.Println("PBP_GO_OK", runtime.GOOS, runtime.GOARCH, runtime.Version())
}

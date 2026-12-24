package main

import "fmt"

func run() error {
	v, err := load()
	if err != nil {
		return err
	}
	fmt.Println("value", v)
	return nil
}

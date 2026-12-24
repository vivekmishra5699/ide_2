package shapes

import "math"

const Pi = math.Pi

type Shape interface {
	Area() float64
	Name() string
}

type Circle struct {
	R float64
}

func (c *Circle) Area() float64 {
	return Pi * c.R * c.R
}

func (c *Circle) Name() string {
	return "circle"
}

func Total(shapes []Shape) float64 {
	t := 0.0
	for _, s := range shapes {
		t += s.Area()
	}
	return t
}

package shapes

import "testing"

func TestTotal(t *testing.T) {
	if Total(nil) != 0 {
		t.Fatal("not zero")
	}
}

func BenchmarkTotal(b *testing.B) {
	for i := 0; i < b.N; i++ {
		Total(nil)
	}
}

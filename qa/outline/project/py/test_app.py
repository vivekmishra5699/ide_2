from app import Dog, area


def test_dog_speaks():
    assert Dog("a").speak() == "woof"


class TestArea:
    def test_unit(self):
        assert area(1) > 3

    def helper(self):
        return 1

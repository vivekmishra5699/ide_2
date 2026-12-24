from models import Dog, Animal


def make() -> Animal:
    pet = Dog()
    return pet


animal = make()
print(animal.speak())
print(undefined_name)

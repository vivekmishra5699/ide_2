class OuterConfigurationManagerForTesting:
    class InnerSerializationStrategyImplementation:
        def serialize_the_configuration_into_a_string(self, value):
            total = 0
            for i in range(200000):
                total += i % 7
            return str(total) + str(value)


print(OuterConfigurationManagerForTesting.InnerSerializationStrategyImplementation().serialize_the_configuration_into_a_string(1))

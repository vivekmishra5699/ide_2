// Prints each user's city.
const users = [
  { name: "ann", address: { city: "Oslo" } },
  { name: "ben" },
];

function cityOf(user) {
  return user.address.city.toUpperCase();
}

for (const u of users) {
  console.log(`${u.name}: ${cityOf(u)}`);
}

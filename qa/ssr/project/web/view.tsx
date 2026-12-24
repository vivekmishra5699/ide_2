export function Button({ label }: { label: string }) {
  return <button onClick={() => console.log("clicked", label)}>{label}</button>;
}

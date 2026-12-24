import { useEffect, useState } from "react";
import { APITester } from "./APITester";
import "./index.css";

function Counter({ step }: { step: number }) {
  const [n, setN] = useState(0);
  useEffect(() => {
    if (n >= 40) return;
    const t = setTimeout(() => setN(n + step), 50);
    return () => clearTimeout(t);
  }, [n, step]);
  console.log("counter", { n, step });
  return <p className="text-xl">Count: {n}</p>;
}

const Greeting = ({ name }: { name: string }) => {
  return <h2 className="text-2xl">Hello, {name}</h2>;
};

export function App() {
  const [data, setData] = useState<unknown>(null);
  useEffect(() => {
    fetch("/api/hello")
      .then((r) => r.json())
      .then((d) => {
        console.info("api says", d);
        setData(d);
      });
  }, []);
  return (
    <div className="max-w-7xl mx-auto p-8 text-center relative z-10">
      <Greeting name="Ada" />
      <Counter step={1} />
      <pre>{JSON.stringify(data)}</pre>
      <APITester />
    </div>
  );
}

export default App;

import { useState } from "react";
import "./index.css";
import "./card.css";

type Item = { id: number; name: string; price: number };

const ITEMS: Item[] = [
  { id: 1, name: "Keyboard", price: 89 },
  { id: 2, name: "Mouse", price: 25 },
  { id: 3, name: "Monitor", price: 240 },
];

function Price({ value }: { value: number }) {
  return <span className="price font-mono text-emerald-400">${value}</span>;
}

function Row({ item }: { item: Item }) {
  return (
    <li className="flex items-center justify-between gap-4 px-4 py-2 border-b border-white/10">
      <span className="text-left">{item.name}</span>
      <Price value={item.price} />
    </li>
  );
}

const Card = ({ title, children }: { title: string; children: React.ReactNode }) => {
  return (
    <section className="card rounded-xl bg-[#1a1a1a] p-6 shadow-lg">
      <h2 className="text-2xl font-bold mb-4">{title}</h2>
      {children}
    </section>
  );
};

export function App() {
  const [count, setCount] = useState(0);
  return (
    <div className="max-w-xl mx-auto p-8 text-center relative z-10">
      <Card title="Shop">
        <ul className="list-none p-0 m-0">
          {ITEMS.map((it) => (
            <Row key={it.id} item={it} />
          ))}
        </ul>
        <button id="buy" className="mt-4 px-4 py-2 rounded bg-blue-600 hover:bg-blue-500" onClick={() => setCount(count + 1)}>
          Bought {count}
        </button>
      </Card>
    </div>
  );
}

export default App;

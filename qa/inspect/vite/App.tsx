import { useState } from 'react'
import './App.css'

type Todo = { id: number; title: string; done: boolean }

function Badge({ n }: { n: number }) {
  return <b className="badge">{n}</b>
}

function TodoItem({ todo }: { todo: Todo }) {
  return (
    <li className={todo.done ? 'todo done' : 'todo'} data-id={todo.id}>
      <span className="mark">{todo.done ? '✓' : '·'}</span> {todo.title}
    </li>
  )
}

function TodoList({ todos }: { todos: Todo[] }) {
  return (
    <ul className="todos">
      {todos.map((t) => (
        <TodoItem key={t.id} todo={t} />
      ))}
    </ul>
  )
}

function Header({ count }: { count: number }) {
  return (
    <header className="header">
      <h1>Todos</h1>
      <Badge n={count} />
    </header>
  )
}

const TODOS: Todo[] = [
  { id: 1, title: 'Write the inspector', done: true },
  { id: 2, title: 'Test it on Vite', done: false },
  { id: 3, title: 'Test it on Bun', done: false },
]

function App() {
  const [clicks, setClicks] = useState(0)
  return (
    <main className="app">
      <Header count={TODOS.length} />
      <TodoList todos={TODOS} />
      <button id="add" className="counter" onClick={() => setClicks(clicks + 1)}>
        clicked {clicks}
      </button>
    </main>
  )
}

export default App

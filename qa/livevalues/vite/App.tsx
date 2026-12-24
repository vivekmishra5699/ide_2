import { useEffect, useState } from 'react'
import './App.css'

type Todo = { id: number; title: string; done: boolean }

function TodoItem({ todo }: { todo: Todo }) {
  console.debug('item', todo.id)
  return <li>{todo.done ? '✓' : '·'} {todo.title}</li>
}

function Ticker() {
  const [t, setT] = useState(0)
  useEffect(() => {
    if (t >= 25) return
    const id = setTimeout(() => setT(t + 1), 30)
    return () => clearTimeout(id)
  }, [t])
  if (t === 20) console.warn('ticker reached', t)
  return <p>tick {t}</p>
}

function App() {
  const [todos, setTodos] = useState<Todo[]>([])
  useEffect(() => {
    fetch('/todos.json')
      .then((r) => r.json())
      .then((list: Todo[]) => {
        console.log('todos', list)
        setTodos(list)
      })
    fetch('/nope.json').catch(() => {})
  }, [])
  return (
    <main>
      <h1>Todos</h1>
      <Ticker />
      <ul>
        {todos.map((t) => (
          <TodoItem key={t.id} todo={t} />
        ))}
      </ul>
      <button id="b1" onClick={() => console.log('clicked one')}>one</button>
      <button id="b2" onClick={() => { console.log('clicked two') }}>two</button>
      <button id="b3" onClick={() => console.info('same')}>three</button>
      <button id="b4" onClick={() => console.info('same')}>four</button>
    </main>
  )
}

export default App

// Takes any one string: Vite's own `[vite] connected.` must not land here.
const dbg = (m: string) => console.debug(m)
void dbg

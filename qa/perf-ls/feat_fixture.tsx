import { useState } from 'react'

type Todo = { id: number; title: string }

function show(todo: Todo, count: number) {
  return todo.title + count
}

export function Feat() {
  const [items] = useState<Todo[]>([])
  const bad: number = 'oops'
  const first = items[0]
  show(first, 3)
  const label = formatTi
  const up = formatTitle(label)
  return <p>{label}{bad}{up}</p>
}
function   ugly( a:number,b:number ){return a+b}
export const total = ugly(1,2)

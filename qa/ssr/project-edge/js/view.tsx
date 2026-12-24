export const V = ({n}: {n: number}) => (
  <div onClick={() => console.log("click", n)}>
    {n > 1 ? console.log(n) : null}
  </div>
);

const mod = import('./util/format');
export default function Lazy() {
  return <div>{String(mod)}</div>;
}

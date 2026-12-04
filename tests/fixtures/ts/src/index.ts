import { format, Formatter } from './util/format';
import type { Options } from './util';
export * from './util/format';

/** Entry point. */
export function main(opts: Options): string {
  return format(opts.name);
}

export const run = async (n: number): Promise<void> => {
  const f = new Formatter();
  f.render(n);
};

export type Big = { alpha: string; beta: number; gamma: boolean; delta: string[]; epsilon: Record<string, number>; zeta: null };

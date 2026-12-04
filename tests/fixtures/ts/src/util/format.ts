export function format(s: string): string {
  return `[${s}]`;
}

export class Formatter {
  private count = 0;
  /** Renders a value. */
  render(v: number): string {
    this.count++;
    return format(String(v));
  }
  #hidden(): void {}
}

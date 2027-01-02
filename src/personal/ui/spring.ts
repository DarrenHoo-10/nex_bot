/** One critically damped value: it follows a finger, keeps its speed on release, and never overshoots from rest.
 * `step` advances by real time, so 60 and 120 Hz screens feel the same. */
export class Spring {
  velocity = 0;
  target: number;
  private readonly damping: number;
  constructor(public value: number, private readonly stiffness = 420) { this.target = value; this.damping = 2 * Math.sqrt(stiffness); }
  step(seconds: number) {
    // Small fixed steps stay stable when a frame is late.
    for (let left = Math.min(seconds, 0.064); left > 0; left -= 0.004) {
      const dt = Math.min(left, 0.004);
      this.velocity += ((this.target - this.value) * this.stiffness - this.velocity * this.damping) * dt;
      this.value += this.velocity * dt;
    }
  }
  get resting() { return Math.abs(this.target - this.value) < 0.05 && Math.abs(this.velocity) < 0.5; }
  snap(value = this.target) { this.value = this.target = value; this.velocity = 0; }
}

import { useEffect, useRef } from 'react';
import type { RefObject } from 'react';
import { speed } from 'oink-ui';
import { FLY_MS, PIVOT, createRope, pose, tailRest } from './flight';

const TAIL_POINTS = 26;

const POINTER = 'M10 8V38L33 28.5Z';
const PORTAL = 'M24 14H51A5 5 0 0 1 56 19V39A5 5 0 0 1 51 44H35M17 34V49A5 5 0 0 0 22 54H45A5 5 0 0 0 50 49V44';

// Animate the pointer rigidly and translate the linked portal out on leave.
function useFly(leaving: boolean, flyer: RefObject<SVGGElement | null>, ptr: RefObject<SVGGElement | null>, portal: RefObject<SVGPathElement | null>) {
  useEffect(() => {
    if (!leaving) return;
    const s = speed();
    const f = flyer.current, g = ptr.current, t = portal.current;
    if (!f || !g || !t || s <= 0) return;
    const rope = createRope(tailRest(TAIL_POINTS));
    const start = performance.now();
    let raf = 0;
    const frame = (now: number) => {
      const ms = Math.min(FLY_MS, (now - start) / s);
      rope.advance(ms);
      const ps = pose(ms / FLY_MS);
      g.setAttribute('transform', `translate(${ps.x.toFixed(2)} ${ps.y.toFixed(2)}) rotate(${ps.rot.toFixed(2)} ${PIVOT.x} ${PIVOT.y})`);
      const tt = ms / FLY_MS;
      f.style.opacity = String(tt < 0.8 ? 1 : 1 - (tt - 0.8) / 0.2);
      if (ms < FLY_MS) raf = requestAnimationFrame(frame);
    };
    raf = requestAnimationFrame(frame);
    return () => cancelAnimationFrame(raf);
  }, [leaving]);
}

export function WelcomeLogo({ leaving }: { leaving: boolean }) {
  const flyer = useRef<SVGGElement>(null);
  const ptr = useRef<SVGGElement>(null);
  const portal = useRef<SVGPathElement>(null);
  useFly(leaving, flyer, ptr, portal);
  return (
    <div className="ob-logo" data-leaving={leaving ? '' : undefined} role="img" aria-label="Together">
      <svg className="ob-logo__mark" viewBox="0 0 64 64" aria-hidden>
        <g ref={flyer}>
          <path className="ob-logo__tail brand-tail" d={PORTAL} pathLength={1} ref={portal} />
          <g className="ob-logo__ptr" ref={ptr}>
            <path className="ob-logo__ptr-path" d={POINTER} pathLength={1} />
          </g>
        </g>
      </svg>
      <svg className="ob-logo__word ob-in" viewBox="0 0 260 64" style={{ '--d': '0.25s' } as React.CSSProperties} aria-hidden>
        <text x="130" y="47" textAnchor="middle" fill="var(--ink)" fontSize="48" fontWeight="700" letterSpacing="-1.2">Together</text>
      </svg>
    </div>
  );
}

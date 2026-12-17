import { useEffect, useRef } from 'react';

export function MotiveFieldCanvas() {
  const canvasRef = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const reduceMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    let rafId = 0;
    let width = (canvas.width = window.innerWidth);
    let height = (canvas.height = window.innerHeight);

    const mouse = { x: width * 0.68, y: height * 0.3, tx: width * 0.68, ty: height * 0.3 };
    let scrollY = window.scrollY;
    let time = 0;

    const onResize = () => {
      width = canvas.width = window.innerWidth;
      height = canvas.height = window.innerHeight;
    };

    const onMove = (e: PointerEvent) => {
      mouse.tx = e.clientX;
      mouse.ty = e.clientY;
    };

    const onScroll = () => {
      scrollY = window.scrollY;
    };

    window.addEventListener('resize', onResize);
    window.addEventListener('pointermove', onMove, { passive: true });
    window.addEventListener('scroll', onScroll, { passive: true });

    const render = () => {
      time += 0.006;
      mouse.x += (mouse.tx - mouse.x) * 0.05;
      mouse.y += (mouse.ty - mouse.y) * 0.05;

      // Rich warm espresso ground (#12100E)
      ctx.fillStyle = '#12100e';
      ctx.fillRect(0, 0, width, height);

      // Single subdued burnt-vermilion radial bleed (4% opacity, editorial warmth)
      const spot = ctx.createRadialGradient(
        mouse.x,
        mouse.y,
        0,
        mouse.x,
        mouse.y,
        Math.max(width, height) * 0.48
      );
      spot.addColorStop(0, 'rgba(217, 83, 56, 0.065)');
      spot.addColorStop(0.55, 'rgba(229, 181, 111, 0.02)');
      spot.addColorStop(1, 'rgba(18, 16, 14, 0)');
      ctx.fillStyle = spot;
      ctx.fillRect(0, 0, width, height);

      // Architectural hair-thin drafting grid
      const grid = 84;
      const offsetY = -(scrollY * 0.08) % grid;
      ctx.strokeStyle = 'rgba(245, 242, 238, 0.025)';
      ctx.lineWidth = 1;
      ctx.beginPath();
      for (let x = 0; x < width; x += grid) {
        ctx.moveTo(x, 0);
        ctx.lineTo(x, height);
      }
      for (let y = offsetY; y < height; y += grid) {
        ctx.moveTo(0, y);
        ctx.lineTo(width, y);
      }
      ctx.stroke();

      // Subtle warm amber & rust precision wave contours
      for (let w = 0; w < 5; w++) {
        const yBase = height * (0.24 + w * 0.14);
        const alpha = 0.05 + (5 - w) * 0.012;
        ctx.strokeStyle =
          w % 2 === 0 ? `rgba(217, 83, 56, ${alpha})` : `rgba(229, 181, 111, ${alpha * 0.85})`;
        ctx.lineWidth = 1;
        ctx.beginPath();

        for (let x = 0; x <= width; x += 28) {
          const distCursor = Math.hypot(x - mouse.x, yBase - mouse.y);
          const lift = distCursor < 240 ? Math.sin((1 - distCursor / 240) * Math.PI) * -22 : 0;
          const wave =
            Math.sin(x * 0.004 + time + w * 0.85) * 22 +
            Math.cos(x * 0.002 - time * 0.7 + scrollY * 0.0018) * 12;
          const py = yBase + wave + lift;
          if (x === 0) ctx.moveTo(x, py);
          else ctx.lineTo(x, py);
        }
        ctx.stroke();
      }

      if (!reduceMotion) {
        rafId = requestAnimationFrame(render);
      }
    };

    render();
    return () => {
      cancelAnimationFrame(rafId);
      window.removeEventListener('resize', onResize);
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('scroll', onScroll);
    };
  }, []);

  return <canvas ref={canvasRef} className="motive-canvas" aria-hidden="true" />;
}

import { Canvas, useFrame, useThree } from '@react-three/fiber'
import { Edges, Float, RoundedBox } from '@react-three/drei'
import { useRef } from 'react'
import * as THREE from 'three'

type ForgeProps = {
  progress: number
}

const accent = '#f2552c'
const cyan = '#00a6a6'
const ink = '#171b1c'
const steel = '#d7d9d2'

function Container({ y, delay }: { y: number; delay: number }) {
  const ref = useRef<THREE.Group>(null)

  useFrame(({ clock }) => {
    if (!ref.current) return
    ref.current.position.y = y + Math.sin(clock.elapsedTime * 0.8 + delay) * 0.045
  })

  return (
    <group ref={ref}>
      <RoundedBox args={[2.8, 0.82, 1.1]} radius={0.07} smoothness={4}>
        <meshStandardMaterial color={steel} roughness={0.55} metalness={0.35} />
        <Edges color={ink} threshold={15} />
      </RoundedBox>
      {[-0.95, -0.48, 0, 0.48, 0.95].map((x) => (
        <mesh key={x} position={[x, 0, 0.56]}>
          <boxGeometry args={[0.035, 0.64, 0.025]} />
          <meshBasicMaterial color={ink} transparent opacity={0.28} />
        </mesh>
      ))}
      <mesh position={[0.95, 0, 0.59]}>
        <circleGeometry args={[0.13, 24]} />
        <meshBasicMaterial color={delay === 0 ? accent : cyan} />
      </mesh>
    </group>
  )
}

function Forge({ progress }: ForgeProps) {
  const assembly = useRef<THREE.Group>(null)
  const ring = useRef<THREE.Mesh>(null)
  const particles = useRef<THREE.Points>(null)
  const { viewport } = useThree()
  const compact = viewport.width < 7
  const particlePositions = useRef(
    Float32Array.from({ length: 90 }, (_, index) => {
      const axis = index % 3
      if (axis === 0) return (Math.random() - 0.5) * 5
      if (axis === 1) return Math.random() * 4 - 1.4
      return (Math.random() - 0.5) * 2
    }),
  )

  useFrame(({ clock }, delta) => {
    if (!assembly.current || !ring.current || !particles.current) return

    const opening = Math.min(1, progress * 5)
    const sectionShift = Math.sin(progress * Math.PI * 2.4)
    const targetX = compact ? 0.8 : 2.35 - progress * 0.9
    const targetY = compact ? 2.05 - progress * 0.5 : sectionShift * 0.35
    assembly.current.position.x = THREE.MathUtils.damp(assembly.current.position.x, targetX, 3, delta)
    assembly.current.position.y = THREE.MathUtils.damp(assembly.current.position.y, targetY, 3, delta)
    assembly.current.rotation.y = clock.elapsedTime * 0.12 + progress * Math.PI * 1.8
    assembly.current.rotation.x = THREE.MathUtils.lerp(-0.16, 0.18, progress)
    assembly.current.scale.setScalar(THREE.MathUtils.lerp(0.72, 1.05, opening))

    ring.current.rotation.z -= delta * (0.35 + progress * 1.8)
    ring.current.scale.setScalar(1 + Math.sin(clock.elapsedTime * 2) * 0.03)
    particles.current.rotation.y += delta * 0.08
  })

  return (
    <>
      <ambientLight intensity={1.7} />
      <directionalLight position={[4, 6, 5]} intensity={4.5} color="#fff4df" />
      <directionalLight position={[-4, 1, 3]} intensity={2.2} color="#76e3e3" />
      <group ref={assembly}>
        <Float speed={1.2} rotationIntensity={0.08} floatIntensity={0.12}>
          <Container y={1} delay={0} />
          <Container y={0} delay={1.4} />
          <Container y={-1} delay={2.8} />
          <mesh ref={ring} rotation={[Math.PI / 2, 0, 0]}>
            <torusGeometry args={[2.15, 0.055, 12, 96]} />
            <meshStandardMaterial color={accent} emissive={accent} emissiveIntensity={0.4} />
          </mesh>
          <mesh rotation={[Math.PI / 2, 0, 0]}>
            <torusGeometry args={[1.88, 0.025, 8, 80]} />
            <meshBasicMaterial color={cyan} />
          </mesh>
        </Float>
      </group>
      <points ref={particles}>
        <bufferGeometry>
          <bufferAttribute attach="attributes-position" args={[particlePositions.current, 3]} />
        </bufferGeometry>
        <pointsMaterial color={accent} size={0.035} transparent opacity={0.62} />
      </points>
      <gridHelper args={[18, 18, '#a7a9a2', '#d7d5cc']} position={[0, -2.65, 0]} />
    </>
  )
}

export default function ForgeScene({ progress }: ForgeProps) {
  return (
    <div className="forge-canvas" aria-hidden="true">
      <Canvas
        dpr={[1, 1.5]}
        camera={{ position: [0, 0.2, 7.5], fov: 42 }}
        gl={{ antialias: true, alpha: true, preserveDrawingBuffer: import.meta.env.DEV }}
      >
        <Forge progress={progress} />
      </Canvas>
    </div>
  )
}
const video = document.querySelector('#hero-video')
const playback = document.querySelector('.hero-playback')
const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)')

function playVideo() {
  video.play().catch(() => {
    // The poster and Play button remain available if autoplay is blocked.
  })
}

playback.hidden = false
playback.addEventListener('click', () => {
  if (video.paused) playVideo()
  else video.pause()
})
video.addEventListener('play', () => {
  playback.textContent = 'Pause background video'
})
video.addEventListener('pause', () => {
  playback.textContent = 'Play background video'
})
reducedMotion.addEventListener('change', (event) => {
  if (event.matches) video.pause()
})

if (!reducedMotion.matches) playVideo()

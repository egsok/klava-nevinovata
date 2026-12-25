import mascot from "../../assets/mascot.webp";

/** Our own mascot, replacing Handy's glove. The file keeps upstream's name so
 *  updates merge cleanly. */
const HandyMascot = ({ className = "" }: { className?: string }) => (
  <img src={mascot} alt="" draggable={false} className={className} />
);

export default HandyMascot;

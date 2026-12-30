import { useChannelDirectory } from "../hooks/useChannelDirectory";
import { useChannelInfo } from "../hooks/useChannels";
import type { ChannelPerson } from "../lib/api";
import { groupFaces } from "../lib/channelPeople";
import { groupMonogram } from "../lib/format";
import PekoAvatar from "./peko/PekoAvatar";
import { PersonFace } from "./PersonFace";

/** The tile at each size, and the letter in a member's face on it. */
const SIZES = {
  sm: { tile: "h-6 w-6 rounded-md text-2xs", letter: "text-[6px]" },
  md: { tile: "h-8 w-8 rounded-lg text-xs", letter: "text-[8px]" },
  xl: { tile: "h-11 w-11 rounded-xl text-[13px]", letter: "text-[10px]" },
  lg: { tile: "h-12 w-12 rounded-xl text-base", letter: "text-[11px]" },
} as const;

/** Where each face sits, by how many there are: its width, left and top, in % of the tile. */
const PLACES: Record<number, { size: number; at: [number, number][] }> = {
  1: { size: 68, at: [[16, 16]] },
  2: { size: 52, at: [[5, 5], [43, 43]] },
  3: { size: 43, at: [[28.5, 5], [5, 52], [52, 52]] },
  4: { size: 43, at: [[5, 5], [52, 5], [5, 52], [52, 52]] },
};

/**
 * A group's icon: its members' faces on a rounded square, at most four
 * (`groupFaces`). Its monogram while nobody can say who is in it.
 * Decorative, as a face is: the name beside it is the label.
 */
export default function GroupFace({
  channelId,
  name,
  size = "md",
}: {
  channelId: string;
  name: string;
  size?: keyof typeof SIZES;
}) {
  const { data: info } = useChannelInfo(channelId);
  const people = groupFaces(info?.people);
  const { tile, letter } = SIZES[size];
  return (
    <span aria-hidden="true" className={`tile relative font-semibold ${tile}`} data-testid="group-face">
      {people.length > 0 ? <Faces channelId={channelId} people={people} letter={letter} /> : groupMonogram(name)}
    </span>
  );
}

function Faces({ channelId, people, letter }: { channelId: string; people: ChannelPerson[]; letter: string }) {
  const directory = useChannelDirectory(channelId);
  const { size, at } = PLACES[people.length];
  return people.map(({ address }, i) => {
    const who = directory.resolve(address);
    return (
      <span
        key={address}
        className={`absolute flex ${letter}`}
        style={{ width: `${size}%`, height: `${size}%`, left: `${at[i][0]}%`, top: `${at[i][1]}%` }}
      >
        {who.peko ? (
          <PekoAvatar peko={who.peko} size="fill" />
        ) : (
          <PersonFace address={address} name={who.label} isYou={who.isYou} size="fill" />
        )}
      </span>
    );
  });
}
